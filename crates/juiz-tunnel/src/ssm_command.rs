//! Arguments for `aws ssm start-session`. Pure, so they can be unit tested.

use std::collections::BTreeMap;

use crate::ssh_command::{validate_port, validate_token};
use crate::{SshTunnelError, SsmEndpoint};

/// Arguments for a Session Manager session that forwards `127.0.0.1:local_port` to `target_host:target_port`
/// as seen from the relay instance.
pub fn port_forwarding_arguments(
    endpoint: &SsmEndpoint,
    target_host: &str,
    target_port: u16,
    local_port: u16,
) -> Result<Vec<String>, SshTunnelError> {
    let target = endpoint.target.trim();
    if !is_instance_id(target) {
        return Err(SshTunnelError::InvalidSetting(
            "the SSM target must be an instance id such as i-0123456789abcdef0".to_string(),
        ));
    }
    validate_token(target_host, "database host")?;
    validate_port(target_port, "database port")?;
    let parameters = BTreeMap::from([
        ("host", [target_host.to_string()]),
        ("portNumber", [target_port.to_string()]),
        ("localPortNumber", [local_port.to_string()]),
    ]);
    let json = serde_json::to_string(&parameters).map_err(|error| SshTunnelError::InvalidSetting(error.to_string()))?;
    let mut arguments: Vec<String> = [
        "ssm",
        "start-session",
        "--target",
        target,
        "--document-name",
        "AWS-StartPortForwardingSessionToRemoteHost",
        "--parameters",
    ]
    .iter()
    .map(|argument| (*argument).to_string())
    .collect();
    arguments.push(json);
    if let Some(profile) = endpoint.aws_profile.as_deref().map(str::trim).filter(|profile| !profile.is_empty()) {
        validate_token(profile, "AWS profile")?;
        arguments.push("--profile".to_string());
        arguments.push(profile.to_string());
    }
    if let Some(region) = endpoint.region.as_deref().map(str::trim).filter(|region| !region.is_empty()) {
        validate_token(region, "AWS region")?;
        arguments.push("--region".to_string());
        arguments.push(region.to_string());
    }
    Ok(arguments)
}

fn is_instance_id(target: &str) -> bool {
    target.strip_prefix("i-").or_else(|| target.strip_prefix("mi-")).is_some_and(|hex| {
        !hex.is_empty() && hex.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    })
}
