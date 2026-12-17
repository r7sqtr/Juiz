//! Ports of `SessionIntegrationTests` and `ExtraConnectionIntegrationTests`: direct sessions, sessions through the
//! test SSH server (host-key trust, jump hosts, password login, failures), and read-only safe mode.

mod common;

use std::time::{Duration, Instant};

use juiz_core::{DatabaseError, DatabaseKind, ErrorKind};
use juiz_session::{DatabaseSession, SessionError, SessionFactory, SessionHealth};
use juiz_store::SafeMode;
use juiz_tunnel::SshTunnelError;
use common::{TemporaryKnownHosts, text};

fn open_error(result: Result<DatabaseSession, SessionError>) -> SessionError {
    match result {
        Ok(_) => panic!("expected the session not to open"),
        Err(error) => error,
    }
}

fn tunnel_error(error: SessionError) -> SshTunnelError {
    match error {
        SessionError::Tunnel(error) => error,
        SessionError::Database(error) => panic!("expected an SSH tunnel error, got a database error: {error}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn connects_directly_from_profile() {
    if !common::enabled() {
        return;
    }
    let _serial = common::serial().await;
    let known_hosts = TemporaryKnownHosts::new();
    let factory = SessionFactory::new(known_hosts.ssh_options());
    let profile = common::targets().remove(2).profile("direct");

    let version = factory.test(&profile, Some(common::password()), None).await.unwrap();

    assert!(version.starts_with("18"), "{version}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn connects_through_ssh_after_trusting_host_key() {
    if !common::enabled() {
        return;
    }
    let _serial = common::serial().await;
    for target in common::ssh_targets() {
        let known_hosts = TemporaryKnownHosts::new();
        let factory = SessionFactory::new(known_hosts.ssh_options());
        let profile = common::ssh_profile(&target);

        let error = open_error(factory.open(&profile, Some(common::password()), None).await);
        assert_eq!(error, SessionError::Tunnel(SshTunnelError::UnknownHostKey { host: "127.0.0.1".into() }), "{}", target.name);

        let host_keys = factory.probe_host_key(&profile).await.unwrap();
        assert!(
            host_keys.fingerprints.iter().any(|fingerprint| fingerprint.contains("SHA256:") && fingerprint.contains("ED25519")),
            "{}: {:?}",
            target.name,
            host_keys.fingerprints
        );
        factory.trust(&host_keys).unwrap();

        let session = factory.open(&profile, Some(common::password()), None).await.unwrap();
        let tunnel_port = session.tunnel_port().unwrap_or_else(|| panic!("{}: no tunnel port", target.name));
        assert!(common::is_in_use(tunnel_port), "{}", target.name);
        assert_eq!(common::rows(session.connection(), "SELECT 1").await, vec![vec![text("1")]], "{}", target.name);

        session.close().await;
        assert!(common::refuses_connections(tunnel_port), "{}", target.name);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refuses_changed_host_key() {
    if !common::enabled() {
        return;
    }
    let _serial = common::serial().await;
    let known_hosts = TemporaryKnownHosts::new();
    std::fs::create_dir_all(known_hosts.path.parent().unwrap()).unwrap();
    let impostor = "[127.0.0.1]:2222 ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIBj1nDvN0Ckt4dHkgZQ2r9Qe1E3oQb3oVqWm4Rj7Yx0P\n";
    std::fs::write(&known_hosts.path, impostor).unwrap();
    let factory = SessionFactory::new(known_hosts.ssh_options());
    let profile = common::ssh_profile(&common::ssh_targets()[2]);

    let error = tunnel_error(open_error(factory.open(&profile, Some(common::password()), None).await));

    assert!(matches!(error, SshTunnelError::HostKeyChanged { .. }), "expected HostKeyChanged, got {error:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reports_authentication_failure() {
    if !common::enabled() {
        return;
    }
    let _serial = common::serial().await;
    let known_hosts = TemporaryKnownHosts::new();
    let factory = SessionFactory::new(known_hosts.ssh_options());
    let mut profile = common::ssh_profile(&common::ssh_targets()[2]);
    factory.trust(&factory.probe_host_key(&profile).await.unwrap()).unwrap();
    if let Some(ssh) = profile.ssh.as_mut() {
        ssh.identity_file = Some("/nonexistent/juiz-test-key".into());
    }

    let error = tunnel_error(open_error(factory.open(&profile, Some(common::password()), None).await));

    assert!(matches!(error, SshTunnelError::AuthenticationFailed { .. }), "expected AuthenticationFailed, got {error:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn read_only_safe_mode_is_enforced_by_the_server() {
    if !common::enabled() {
        return;
    }
    let _serial = common::serial().await;
    for target in common::targets() {
        let mut profile = target.profile("read-only");
        profile.safe_mode = SafeMode::ReadOnly;
        let known_hosts = TemporaryKnownHosts::new();
        let session = SessionFactory::new(known_hosts.ssh_options()).open(&profile, Some(common::password()), None).await.unwrap();

        let rows = session.connection().query_rows("SELECT 1").await.unwrap();
        assert_eq!(rows, vec![vec![text("1")]], "{}", target.name);

        let error: DatabaseError =
            session.connection().execute("INSERT INTO edit_samples (label) VALUES ('should not be written')").await.unwrap_err();
        assert_eq!(error.kind, ErrorKind::Server, "{}", target.name);
        let expected_code = if target.is_mysql() { "1792" } else { "25006" };
        assert_eq!(error.code.as_deref(), Some(expected_code), "{}", target.name);

        session.close().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn connects_through_jump_host_after_trusting_each_hop() {
    if !common::enabled() {
        return;
    }
    let _serial = common::serial().await;
    let known_hosts = TemporaryKnownHosts::new();
    let factory = SessionFactory::new(known_hosts.ssh_options());
    let mut profile = common::ssh_profile(&common::ssh_targets()[2]);
    let key = Some(common::ssh_key_path());
    let jump = common::ssh_endpoint("127.0.0.1", Some(common::SSH_PORT), "tunnel", key.clone());
    let mut endpoint = common::ssh_endpoint("127.0.0.1", Some(22), "tunnel", key);
    endpoint.jump_hosts = vec![jump];
    profile.ssh = Some(endpoint);

    let mut trusted_hops = 0;
    while trusted_hops < 3 {
        match factory.open(&profile, Some(common::password()), None).await {
            Ok(session) => {
                let rows = session.connection().query_rows("SELECT 1").await.unwrap();
                assert_eq!(rows, vec![vec![text("1")]]);
                session.close().await;
                break;
            }
            Err(SessionError::Tunnel(SshTunnelError::UnknownHostKey { .. })) => {
                factory.trust(&factory.probe_host_key(&profile).await.unwrap()).unwrap();
                trusted_hops += 1;
            }
            Err(error) => panic!("unexpected error: {error:?}"),
        }
    }
    assert_eq!(trusted_hops, 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn logs_in_with_password_through_askpass() {
    if !common::enabled() {
        return;
    }
    let _serial = common::serial().await;
    let known_hosts = TemporaryKnownHosts::new();
    let factory = SessionFactory::new(known_hosts.ssh_options());
    let mut profile = common::ssh_profile(&common::ssh_targets()[2]);
    let mut endpoint = common::ssh_endpoint("127.0.0.1", Some(common::SSH_PORT), "tunnelpw", None);
    endpoint.uses_password = true;
    profile.ssh = Some(endpoint);
    factory.trust(&factory.probe_host_key(&profile).await.unwrap()).unwrap();

    let session = factory.open(&profile, Some(common::password()), Some(common::password())).await.unwrap();
    let rows = session.connection().query_rows("SELECT 1").await.unwrap();
    assert_eq!(rows, vec![vec![text("1")]]);
    session.close().await;

    let error = tunnel_error(open_error(factory.open(&profile, Some(common::password()), Some("definitely-wrong".into())).await));
    assert!(matches!(error, SshTunnelError::AuthenticationFailed { .. }), "expected AuthenticationFailed, got {error:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fails_fast_when_bastion_is_unreachable() {
    if !common::enabled() {
        return;
    }
    let _serial = common::serial().await;
    let known_hosts = TemporaryKnownHosts::new();
    let factory = SessionFactory::new(known_hosts.ssh_options());
    let mut profile = common::ssh_profile(&common::ssh_targets()[2]);
    if let Some(ssh) = profile.ssh.as_mut() {
        ssh.port = Some(1);
    }

    let started = Instant::now();
    let error = open_error(factory.open(&profile, Some(common::password()), None).await);
    let duration = started.elapsed();

    tunnel_error(error);
    assert!(duration < Duration::from_secs(6), "{duration:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn opens_separate_read_only_connections_for_the_same_session() {
    if !common::enabled() {
        return;
    }
    let _serial = common::serial().await;
    let mut profile = common::targets().remove(2).profile("tabs");
    profile.safe_mode = SafeMode::ReadOnly;
    let known_hosts = TemporaryKnownHosts::new();
    let session = SessionFactory::new(known_hosts.ssh_options()).open(&profile, Some(common::password()), None).await.unwrap();
    let tab = session.open_connection(Some(common::password()), None).await.unwrap();

    let session_pid = session.connection().query_rows("SELECT pg_backend_pid()").await.unwrap().first().and_then(|row| row.first()).and_then(|cell| cell.text());
    let tab_pid = tab.query_rows("SELECT pg_backend_pid()").await.unwrap().first().and_then(|row| row.first()).and_then(|cell| cell.text());
    assert_ne!(session_pid, tab_pid);
    assert!(tab.execute("INSERT INTO edit_samples (label) VALUES ('no')").await.is_err());

    tab.close().await.unwrap();
    session.close().await;
}

/// Not in the Swift suite: `check_health` of a tunnelled session while alive, while busy and after closing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reports_health_of_a_tunnelled_session() {
    if !common::enabled() {
        return;
    }
    let _serial = common::serial().await;
    let known_hosts = TemporaryKnownHosts::new();
    let factory = SessionFactory::new(known_hosts.ssh_options());
    let profile = common::ssh_profile(&common::ssh_targets()[2]);
    factory.trust(&factory.probe_host_key(&profile).await.unwrap()).unwrap();
    let session = factory.open(&profile, Some(common::password()), None).await.unwrap();
    assert_eq!(session.profile().kind, DatabaseKind::PostgreSql);

    assert!(session.is_tunnel_running());
    assert_eq!(session.check_health(Duration::from_secs(5)).await, SessionHealth::Alive);

    let busy = session.connection().clone();
    let sleeping = tokio::spawn(async move { busy.execute("SELECT pg_sleep(3)").await });
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        session.check_health(Duration::from_secs(1)).await,
        SessionHealth::Lost("The server did not answer for 1 seconds.".into())
    );
    sleeping.await.unwrap().unwrap();

    let extra = session.open_connection(Some(common::password()), None).await.unwrap();

    session.close().await;
    assert!(!session.is_tunnel_running());
    assert_eq!(session.open_connection(Some(common::password()), None).await.unwrap_err().message, "The SSH or AWS tunnel stopped.");
    assert_eq!(extra.cancel_current_query().await.unwrap_err().message, "The SSH or AWS tunnel stopped.");
    assert_eq!(session.check_health(Duration::from_secs(5)).await, SessionHealth::Lost("The SSH or AWS tunnel stopped.".into()));
}
