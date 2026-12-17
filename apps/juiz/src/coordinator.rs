use std::sync::Arc;

use juiz_session::{DatabaseSession, SessionError};
use juiz_store::{ConnectionProfile, SecretKind};
use juiz_tunnel::SshTunnelError;
use gpui_kit::*;

use crate::app_state::AppState;
use crate::i18n::{tr, trf};
use crate::runtime;

/// Shows a native prompt in `window` once the current update has finished, so it also works from that window's
/// own event handlers (a window cannot be updated again while it is being updated). Resolves to the index of the
/// button the user chose, or `None` when the window is gone.
pub fn prompt(window: AnyWindowHandle, level: PromptLevel, message: SharedString, detail: Option<String>, buttons: Vec<PromptButton>, cx: &mut App) -> Task<Option<usize>> {
    cx.spawn(async move |cx| {
        let receiver = cx.update(|cx| window.update(cx, |_, window, cx| window.prompt(level, &message, detail.as_deref(), &buttons, cx)).ok())?;
        receiver.await.ok()
    })
}

/// Shows a warning with one OK button in `window`.
pub fn show_error(window: AnyWindowHandle, title: SharedString, detail: String, cx: &mut App) {
    prompt(window, PromptLevel::Warning, title, Some(detail), vec![PromptButton::Ok(tr("OK"))], cx).detach();
}

/// Asks whether to trust an SSH host key. Resolves to `true` when the user chose to trust it.
async fn confirm_trust(window: AnyWindowHandle, host: String, fingerprints: Vec<String>, previously_known: bool, cx: &mut AsyncApp) -> bool {
    if previously_known {
        return confirm_other_key(window, host, fingerprints, cx).await;
    }
    let message = trf("Trust the SSH host key of %@?", &[&host]);
    let detail = format!(
        "{} {}\n\n{}",
        tr("Juiz has not connected to this host before. Check that the fingerprint matches the one your administrator gave you."),
        tr("The key is saved to Juiz's own known_hosts file. ~/.ssh/known_hosts is not changed."),
        fingerprints.join("\n")
    );
    let answer = cx.update(|cx| prompt(window, PromptLevel::Warning, message, Some(detail), vec![PromptButton::Ok(tr("Trust and Connect")), PromptButton::Cancel(tr("Cancel"))], cx));
    answer.await == Some(0)
}

/// Asks whether to trust a key of a host that other keys are saved for. Return cancels.
async fn confirm_other_key(window: AnyWindowHandle, host: String, fingerprints: Vec<String>, cx: &mut AsyncApp) -> bool {
    let message = trf("%@ presents a different SSH host key", &[&host]);
    let detail = format!(
        "{}\n\n{}",
        tr("Another key is already saved for this host, so someone may be intercepting the connection. Continue only if your administrator confirms that this key is new."),
        fingerprints.join("\n")
    );
    let buttons = vec![PromptButton::Ok(tr("Cancel")), PromptButton::Other(tr("Trust the Different Key"))];
    let answer = cx.update(|cx| prompt(window, PromptLevel::Critical, message, Some(detail), buttons, cx));
    answer.await == Some(1)
}

/// Opens a session, asking the user in `window` about each unknown SSH host key along the way (jump hosts first).
/// Resolves to `None` when the user declined to trust a host key.
pub async fn open_session(
    profile: ConnectionProfile,
    password: Option<String>,
    ssh_password: Option<String>,
    window: AnyWindowHandle,
    cx: &mut AsyncApp,
) -> Result<Option<Arc<DatabaseSession>>, SessionError> {
    let factory = cx.update(|cx| AppState::get(cx).factory.clone());
    let maximum_prompts = profile.ssh.as_ref().map_or(0, |ssh| ssh.jump_hosts.len()) + 1;
    let mut prompts = 0;
    loop {
        let opening = {
            let factory = factory.clone();
            let profile = profile.clone();
            let password = password.clone();
            let ssh_password = ssh_password.clone();
            runtime::spawn(async move { factory.open(&profile, password, ssh_password).await }).await
        };
        match opening {
            Some(Ok(session)) => return Ok(Some(Arc::new(session))),
            Some(Err(error)) if error.is_unknown_host_key() && prompts < maximum_prompts => {
                prompts += 1;
                let probing = {
                    let factory = factory.clone();
                    let profile = profile.clone();
                    runtime::spawn(async move { factory.probe_host_key(&profile).await }).await
                };
                let host_keys = match probing {
                    Some(Ok(host_keys)) => host_keys,
                    Some(Err(error)) => return Err(SessionError::Tunnel(error)),
                    None => return Err(SessionError::Tunnel(SshTunnelError::Stopped)),
                };
                if !confirm_trust(window, host_keys.host.clone(), host_keys.fingerprints.clone(), host_keys.previously_known, cx).await {
                    return Ok(None);
                }
                factory.trust(&host_keys)?;
            }
            Some(Err(error)) => return Err(error),
            None => return Err(SessionError::Tunnel(SshTunnelError::Stopped)),
        }
    }
}

/// The saved database and SSH passwords of a profile.
pub fn saved_passwords(profile: &ConnectionProfile, cx: &App) -> Result<(Option<String>, Option<String>), String> {
    let passwords = AppState::get(cx).passwords.clone();
    let password = passwords.database_password(profile.id).map_err(|error| error.to_string())?;
    let ssh_password = if profile.ssh.as_ref().is_some_and(|ssh| ssh.uses_password) {
        passwords.password(profile.id, SecretKind::Ssh).map_err(|error| error.to_string())?
    } else {
        None
    };
    Ok((password, ssh_password))
}

/// Brings an open workspace of the profile forward, or connects with the saved passwords and adds a workspace
/// to the main window. Questions and errors are shown in `window`.
pub fn connect(profile: ConnectionProfile, window: &mut Window, cx: &mut App) {
    crate::trace::mark("connect: requested");
    if crate::shell::activate_workspace_of(profile.id, cx) {
        crate::trace::mark("connect: open workspace brought forward");
        return;
    }
    let handle = window.window_handle();
    let title = trf("Could not connect to %@", &[&profile.name]);
    let (password, ssh_password) = match saved_passwords(&profile, cx) {
        Ok(passwords) => passwords,
        Err(error) => {
            crate::trace::mark("connect: failed (saved passwords unreadable)");
            show_error(handle, title, error, cx);
            return;
        }
    };
    crate::trace::mark("connect: started");
    cx.spawn(async move |cx| {
        match open_session(profile.clone(), password.clone(), ssh_password.clone(), handle, cx).await {
            Ok(Some(session)) => {
                crate::trace::mark("connect: session open");
                let server_version = session.connection().server_version().to_string();
                let profile_id = profile.id;
                cx.update(|cx| {
                    crate::shell::add_workspace(session, password, ssh_password, cx);
                    crate::trace::mark("connect: workspace added");
                    crate::connections::record_connection(profile_id, &server_version, cx);
                    crate::connections::close_list(cx);
                });
            }
            Ok(None) => crate::trace::mark("connect: cancelled (host key not trusted)"),
            Err(error) => {
                crate::trace::mark("connect: failed");
                let _ = cx.update(|cx| show_error(handle, title, tr(&error.to_string()).to_string(), cx));
            }
        }
    })
    .detach();
}

/// Connects with unsaved form values, reads the server version, and disconnects.
/// Resolves to `None` when the user declined to trust the SSH host key.
pub fn test_connection(
    profile: ConnectionProfile,
    password: Option<String>,
    ssh_password: Option<String>,
    window: &mut Window,
    cx: &mut App,
) -> Task<Result<Option<String>, SessionError>> {
    let handle = window.window_handle();
    cx.spawn(async move |cx| {
        let Some(session) = open_session(profile, password, ssh_password, handle, cx).await? else {
            return Ok(None);
        };
        let version = session.connection().server_version().to_string();
        runtime::spawn(async move { session.close().await }).await;
        Ok(Some(version))
    })
}
