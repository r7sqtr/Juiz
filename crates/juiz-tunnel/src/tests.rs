use std::time::Duration;

use crate::{SshEndpoint, SshTunnelError, SshTunnelOptions, SsmEndpoint};

fn adjacent_pair(arguments: &[String], flag: &str, value: &str) -> bool {
    arguments.windows(2).any(|pair| pair[0] == flag && pair[1] == value)
}

fn contains(arguments: &[String], value: &str) -> bool {
    arguments.iter().any(|argument| argument == value)
}

mod ssh_command_tests {
    use super::*;
    use crate::ssh_command;

    fn options() -> SshTunnelOptions {
        SshTunnelOptions {
            connect_timeout: Duration::from_secs(7),
            ..SshTunnelOptions::new(vec![
                "/Users/me/Library/Application Support/Juiz/known_hosts".to_string(),
                "/Users/me/.ssh/known_hosts".to_string(),
            ])
        }
    }

    #[test]
    fn builds_tunnel_arguments_with_destination_last() {
        let endpoint = SshEndpoint {
            port: Some(2222),
            username: Some("deploy".into()),
            identity_file: Some("~/.ssh/id_ed25519".into()),
            ..SshEndpoint::new("bastion.example.com")
        };

        let arguments = ssh_command::tunnel_arguments(&endpoint, 15432, "db.internal", 5432, &options()).unwrap();

        assert_eq!(arguments[..4], ["-N", "-T", "-L", "127.0.0.1:15432:db.internal:5432"]);
        assert_eq!(arguments[arguments.len() - 2..], ["--", "bastion.example.com"]);
        assert!(contains(&arguments, "BatchMode=yes"));
        assert!(contains(&arguments, "StrictHostKeyChecking=yes"));
        assert!(contains(&arguments, "ExitOnForwardFailure=yes"));
        assert!(contains(&arguments, "ConnectTimeout=7"));
        assert!(contains(
            &arguments,
            r#"UserKnownHostsFile="/Users/me/Library/Application Support/Juiz/known_hosts" "/Users/me/.ssh/known_hosts""#
        ));
        assert!(adjacent_pair(&arguments, "-p", "2222"));
        assert!(adjacent_pair(&arguments, "-l", "deploy"));
        assert!(adjacent_pair(&arguments, "-i", "~/.ssh/id_ed25519"));
        assert!(contains(&arguments, "IdentitiesOnly=yes"));
        assert!(!contains(&arguments, "-F"));
    }

    #[test]
    fn leaves_unset_fields_to_ssh_config() {
        let arguments =
            ssh_command::tunnel_arguments(&SshEndpoint::new("prod-bastion"), 20000, "10.0.0.5", 3306, &options()).unwrap();

        assert!(!contains(&arguments, "-p"));
        assert!(!contains(&arguments, "-l"));
        assert!(!contains(&arguments, "-i"));
        assert!(!contains(&arguments, "IdentitiesOnly=yes"));
    }

    #[test]
    fn brackets_ipv6_target_host() {
        let arguments =
            ssh_command::tunnel_arguments(&SshEndpoint::new("bastion"), 20000, "fd00::5", 5432, &options()).unwrap();

        assert!(contains(&arguments, "127.0.0.1:20000:[fd00::5]:5432"));
    }

    #[test]
    fn passes_config_file_when_set() {
        let isolated = SshTunnelOptions { config_file: Some("/dev/null".into()), ..options() };

        let arguments =
            ssh_command::tunnel_arguments(&SshEndpoint::new("bastion"), 20000, "db", 5432, &isolated).unwrap();

        assert!(adjacent_pair(&arguments, "-F", "/dev/null"));
    }

    #[test]
    fn rejects_unsafe_hosts() {
        for host in ["-oProxyCommand=evil", "bastion host", "", "bas\"tion"] {
            let result = ssh_command::tunnel_arguments(&SshEndpoint::new(host), 20000, "db", 5432, &options());

            assert!(matches!(result, Err(SshTunnelError::InvalidSetting(_))), "accepted {host:?}");
        }
    }

    #[test]
    fn rejects_out_of_range_ports() {
        let endpoint = SshEndpoint { port: Some(0), ..SshEndpoint::new("bastion") };

        let result = ssh_command::tunnel_arguments(&endpoint, 20000, "db", 5432, &options());

        assert!(matches!(result, Err(SshTunnelError::InvalidSetting(_))));
        assert!(serde_json::from_str::<SshEndpoint>(r#"{"host": "bastion", "port": 70000}"#).is_err());
    }

    #[test]
    fn probe_accepts_new_key_without_authenticating() {
        let arguments =
            ssh_command::host_key_probe_arguments(&SshEndpoint::new("bastion"), "/tmp/probe/known_hosts", &options())
                .unwrap();

        assert!(contains(&arguments, "StrictHostKeyChecking=accept-new"));
        assert!(contains(&arguments, "PreferredAuthentications=none"));
        assert!(contains(
            &arguments,
            r#"UserKnownHostsFile="/tmp/probe/known_hosts" "/Users/me/Library/Application Support/Juiz/known_hosts" "/Users/me/.ssh/known_hosts""#
        ));
        assert!(contains(&arguments, "GlobalKnownHostsFile=/dev/null"));
        assert_eq!(arguments[arguments.len() - 3..], ["--", "bastion", "true"]);
    }
}

mod jump_host_and_password_tests {
    use super::*;
    use crate::ssh_command;

    fn options() -> SshTunnelOptions {
        SshTunnelOptions {
            connect_timeout: Duration::from_secs(5),
            ..SshTunnelOptions::new(vec!["/Users/me/Library/Application Support/Juiz/known_hosts".to_string()])
        }
    }

    #[test]
    fn routes_through_jump_host_with_same_host_key_settings() {
        let jump = SshEndpoint { port: Some(2222), username: Some("jump".into()), ..SshEndpoint::new("bastion") };
        let endpoint = SshEndpoint { username: Some("app".into()), jump_hosts: vec![jump], ..SshEndpoint::new("inner") };

        let arguments = ssh_command::tunnel_arguments(&endpoint, 20000, "db", 5432, &options()).unwrap();
        let proxy = arguments.iter().find(|argument| argument.starts_with("ProxyCommand=")).unwrap();

        assert!(proxy.contains("'-W' '[%h]:%p' '--' 'bastion'"));
        assert!(proxy.contains("'-p' '2222' '-l' 'jump'"));
        assert!(proxy.contains(r#"'UserKnownHostsFile="/Users/me/Library/Application Support/Juiz/known_hosts"'"#));
        assert_eq!(arguments[arguments.len() - 2..], ["--", "inner"]);
    }

    #[test]
    fn escapes_nested_proxy_commands_for_each_level() {
        let first = SshEndpoint::new("outer");
        let second = SshEndpoint::new("middle");

        let command = ssh_command::proxy_command(&[first, second], &options()).unwrap();

        assert!(command.contains("[%%h]:%%p"));
        assert!(command.ends_with("'-W' '[%h]:%p' '--' 'middle'"));
    }

    #[test]
    fn lists_hops_in_connection_order() {
        let endpoint = SshEndpoint {
            jump_hosts: vec![SshEndpoint::new("a"), SshEndpoint::new("b")],
            uses_password: true,
            ..SshEndpoint::new("inner")
        };

        let chain = endpoint.hop_chain();

        assert_eq!(chain.iter().map(|hop| hop.host.as_str()).collect::<Vec<_>>(), ["a", "b", "inner"]);
        assert_eq!(chain[1].jump_hosts.iter().map(|hop| hop.host.as_str()).collect::<Vec<_>>(), ["a"]);
        assert_eq!(chain.last().map(|hop| hop.uses_password), Some(true));
        assert_eq!(chain.first().map(|hop| hop.uses_password), Some(false));
    }

    #[test]
    fn password_login_disables_batch_mode_and_keys() {
        let endpoint = SshEndpoint {
            username: Some("ops".into()),
            identity_file: Some("~/.ssh/id".into()),
            uses_password: true,
            ..SshEndpoint::new("bastion")
        };

        let arguments = ssh_command::tunnel_arguments(&endpoint, 20000, "db", 3306, &options()).unwrap();

        assert!(contains(&arguments, "BatchMode=no"));
        assert!(contains(&arguments, "PubkeyAuthentication=no"));
        assert!(contains(&arguments, "NumberOfPasswordPrompts=1"));
        assert!(!contains(&arguments, "-i"));
    }

    #[test]
    fn decodes_endpoints_saved_before_jump_hosts_existed() {
        let endpoint: SshEndpoint = serde_json::from_str(r#"{"host": "bastion", "port": 22}"#).unwrap();

        assert!(endpoint.jump_hosts.is_empty());
        assert!(!endpoint.uses_password);
    }
}

mod ssm_command_tests {
    use super::*;
    use crate::ssm_command;

    #[test]
    fn builds_port_forwarding_session() {
        let endpoint = SsmEndpoint {
            aws_profile: Some("dev".into()),
            region: Some("ap-northeast-1".into()),
            ..SsmEndpoint::new("i-0123456789abcdef0")
        };

        let arguments = ssm_command::port_forwarding_arguments(&endpoint, "db.cluster.local", 3306, 40000).unwrap();

        assert_eq!(
            arguments[..6],
            ["ssm", "start-session", "--target", "i-0123456789abcdef0", "--document-name", "AWS-StartPortForwardingSessionToRemoteHost"]
        );
        assert!(contains(&arguments, r#"{"host":["db.cluster.local"],"localPortNumber":["40000"],"portNumber":["3306"]}"#));
        assert_eq!(arguments[arguments.len() - 4..], ["--profile", "dev", "--region", "ap-northeast-1"]);
    }

    #[test]
    fn rejects_invalid_targets() {
        for target in ["", "web-server", "i-xyz", "i-0123; rm -rf /"] {
            let result = ssm_command::port_forwarding_arguments(&SsmEndpoint::new(target), "db", 3306, 40000);

            assert!(matches!(result, Err(SshTunnelError::InvalidSetting(_))), "accepted {target:?}");
        }
    }
}

mod ssh_tunnel_error_tests {
    use super::*;

    #[test]
    fn recognizes_changed_host_key() {
        let stderr =
            "@@@@@@@@@@@@\n@    WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!     @\nHost key verification failed.";

        assert!(matches!(SshTunnelError::classify(stderr, 255, "h"), SshTunnelError::HostKeyChanged { .. }));
    }

    #[test]
    fn recognizes_unknown_host_key() {
        let stderr = "No ED25519 host key is known for [127.0.0.1]:2222 and you have requested strict checking.\nHost key verification failed.";

        assert_eq!(SshTunnelError::classify(stderr, 255, "h"), SshTunnelError::UnknownHostKey { host: "h".into() });
    }

    #[test]
    fn recognizes_authentication_failure() {
        let error = SshTunnelError::classify("tunnel@127.0.0.1: Permission denied (publickey).", 255, "h");

        assert!(matches!(error, SshTunnelError::AuthenticationFailed { .. }));
    }

    #[test]
    fn keeps_other_failures_with_details() {
        assert_eq!(
            SshTunnelError::classify("ssh: Could not resolve hostname nowhere", 255, "h"),
            SshTunnelError::Exited { status: 255, details: "ssh: Could not resolve hostname nowhere".into() }
        );
    }
}

mod local_port_tests {
    use std::net::TcpListener;

    use crate::local_port;

    #[test]
    fn reserved_port_is_free_afterwards() {
        let port = local_port::reserve().unwrap();

        assert!(port >= 1024);
        assert!(!local_port::is_in_use(port));
    }

    #[test]
    fn detects_listening_socket() {
        let port = local_port::reserve().unwrap();
        let listener = TcpListener::bind(("127.0.0.1", port)).unwrap();

        assert!(local_port::is_in_use(port));
        drop(listener);
    }
}

mod host_key_trust_tests {
    use crate::HostKeyProbeResult;
    use crate::host_keys;

    #[test]
    fn appends_keys_with_owner_only_permissions() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("nested").join("known_hosts");
        let first = HostKeyProbeResult {
            known_hosts_lines: vec!["[127.0.0.1]:2222 ssh-ed25519 AAAAfirst".into()],
            ..HostKeyProbeResult::default()
        };
        let second = HostKeyProbeResult {
            known_hosts_lines: vec!["bastion ssh-ed25519 AAAAsecond".into()],
            ..HostKeyProbeResult::default()
        };

        host_keys::trust(&first, &file).unwrap();
        host_keys::trust(&second, &file).unwrap();

        let contents = std::fs::read_to_string(&file).unwrap();
        assert_eq!(contents, "[127.0.0.1]:2222 ssh-ed25519 AAAAfirst\nbastion ssh-ed25519 AAAAsecond\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        }
    }

    #[test]
    fn starts_a_new_line_after_a_file_without_a_final_newline() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("known_hosts");
        std::fs::write(&file, "old ssh-ed25519 AAAAold").unwrap();
        let result =
            HostKeyProbeResult { known_hosts_lines: vec!["new ssh-ed25519 AAAAnew".into()], ..HostKeyProbeResult::default() };

        host_keys::trust(&result, &file).unwrap();

        assert_eq!(std::fs::read_to_string(&file).unwrap(), "old ssh-ed25519 AAAAold\nnew ssh-ed25519 AAAAnew\n");
    }
}

#[cfg(unix)]
mod process_tests {
    use std::net::TcpListener;
    use std::path::Path;

    use tokio::process::Command;

    use super::*;
    use crate::forwarding::{AskpassHandoff, ForwardingProcess};
    use crate::{SshTunnel, local_port, process_runner};

    #[tokio::test]
    async fn runner_captures_output_and_status() {
        let output = process_runner::run(
            Path::new("/bin/sh"),
            &["-c", "echo out; echo err >&2; exit 3"],
            Duration::from_secs(10),
        )
        .await
        .unwrap();

        assert_eq!(output.status, 3);
        assert_eq!(output.standard_output, "out");
        assert_eq!(output.standard_error, "err");
    }

    #[tokio::test]
    async fn runner_terminates_commands_that_outlive_the_timeout() {
        let started = tokio::time::Instant::now();

        let output = process_runner::run(Path::new("/bin/sleep"), &["30"], Duration::from_millis(200)).await.unwrap();

        assert_eq!(output.status, 15);
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[tokio::test]
    async fn forwarding_reports_the_exit_and_standard_error_of_a_failed_start() {
        let process = ForwardingProcess::new();
        let port = local_port::reserve().unwrap();
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "echo 'tunnel@127.0.0.1: Permission denied (publickey).' >&2; exit 255"]);

        let result = process
            .start(command, port, Duration::from_secs(10), |stderr, status| {
                SshTunnelError::classify(&stderr, status, "h")
            })
            .await;

        assert_eq!(
            result,
            Err(SshTunnelError::AuthenticationFailed { details: "tunnel@127.0.0.1: Permission denied (publickey).".into() })
        );
        assert!(!process.is_running());
    }

    #[tokio::test]
    async fn forwarding_is_ready_once_the_port_is_bound_and_stops() {
        let process = ForwardingProcess::new();
        let port = local_port::reserve().unwrap();
        let listener = TcpListener::bind(("127.0.0.1", port)).unwrap();
        let mut command = Command::new("/bin/sleep");
        command.arg("30");

        process
            .start(command, port, Duration::from_secs(10), |stderr, status| SshTunnelError::Exited { status, details: stderr })
            .await
            .unwrap();

        assert!(process.is_running());
        process.stop().await;
        assert!(!process.is_running());
        drop(listener);
    }

    #[tokio::test]
    async fn forwarding_times_out_and_stops_the_process() {
        let process = ForwardingProcess::new();
        let port = local_port::reserve().unwrap();
        let mut command = Command::new("/bin/sleep");
        command.arg("30");

        let result = process
            .start(command, port, Duration::from_millis(300), |stderr, status| SshTunnelError::Exited { status, details: stderr })
            .await;

        assert_eq!(result, Err(SshTunnelError::TimedOut));
        assert!(!process.is_running());
    }

    #[tokio::test]
    async fn password_tunnel_without_a_saved_password_is_refused() {
        let endpoint = SshEndpoint { uses_password: true, ..SshEndpoint::new("bastion") };
        let tunnel = SshTunnel::new(endpoint, "db", 5432, SshTunnelOptions::new(Vec::new()), None);

        let result = tunnel.start().await;

        assert!(matches!(result, Err(SshTunnelError::InvalidSetting(_))));
        assert!(!tunnel.is_running());
        assert_eq!(tunnel.local_port(), None);
    }

    #[test]
    fn askpass_handoff_keeps_the_password_private_and_removes_it() {
        use std::os::unix::fs::PermissionsExt;

        let handoff = AskpassHandoff::new("pw").unwrap();
        let directory = handoff.directory().to_path_buf();
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;

        assert_eq!(mode(&directory), 0o700);
        assert_eq!(mode(&directory.join("secret")), 0o600);
        assert_eq!(std::fs::read_to_string(directory.join("secret")).unwrap(), "pw");
        assert_eq!(mode(&directory.join("askpass")), 0o700);
        drop(handoff);
        assert!(!directory.exists());
    }
}
