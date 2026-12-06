use std::collections::HashMap;

use juiz_core::DatabaseKind;
use juiz_store::{ConnectionDraft, ConnectionUrl, SshHop};
use uuid::Uuid;

/// The database engine as the form offers it: MariaDB is MySQL's driver under its own name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Engine {
    PostgreSql,
    MySql,
    MariaDb,
}

impl Engine {
    pub const ALL: [Engine; 3] = [Engine::PostgreSql, Engine::MySql, Engine::MariaDb];

    /// The engine a draft is set to.
    pub fn of(draft: &ConnectionDraft) -> Engine {
        match draft.kind() {
            DatabaseKind::PostgreSql => Engine::PostgreSql,
            DatabaseKind::MySql if draft.is_maria_db => Engine::MariaDb,
            DatabaseKind::MySql => Engine::MySql,
        }
    }

    /// Sets the draft's engine; a port still at the old engine's default follows.
    pub fn apply(self, draft: &mut ConnectionDraft) {
        match self {
            Engine::PostgreSql => {
                draft.set_kind(DatabaseKind::PostgreSql);
                draft.is_maria_db = false;
            }
            Engine::MySql => {
                draft.set_kind(DatabaseKind::MySql);
                draft.is_maria_db = false;
            }
            Engine::MariaDb => {
                draft.set_kind(DatabaseKind::MySql);
                draft.is_maria_db = true;
            }
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Engine::PostgreSql => "PostgreSQL",
            Engine::MySql => "MySQL",
            Engine::MariaDb => "MariaDB",
        }
    }

    pub fn mark(self) -> &'static str {
        match self {
            Engine::PostgreSql => "PG",
            Engine::MySql => "My",
            Engine::MariaDb => "Ma",
        }
    }
}

/// How an SSH host logs in. Only the last host can use a password.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HopAuth {
    Key,
    Password,
    Agent,
}

/// The way each SSH host of a draft logs in, by hop id. The draft itself only keeps an identity file per hop and
/// whether the last host uses a password; "ssh-agent" is a hop with neither.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HopAuths {
    methods: HashMap<Uuid, HopAuth>,
}

impl HopAuths {
    /// The methods a saved draft implies: a password for the last host when it uses one, a key where a key file is
    /// set, and ssh-agent otherwise.
    pub fn for_draft(draft: &ConnectionDraft) -> HopAuths {
        let hops = draft.ssh_hops();
        let methods = hops
            .iter()
            .enumerate()
            .map(|(index, hop)| {
                let is_last = index + 1 == hops.len();
                let method = if is_last && draft.ssh_uses_password {
                    HopAuth::Password
                } else if hop.identity_file.trim().is_empty() {
                    HopAuth::Agent
                } else {
                    HopAuth::Key
                };
                (hop.id, method)
            })
            .collect();
        HopAuths { methods }
    }

    /// How the hop logs in.
    pub fn method(&self, hop: &SshHop) -> HopAuth {
        self.methods.get(&hop.id).copied().unwrap_or(if hop.identity_file.trim().is_empty() { HopAuth::Agent } else { HopAuth::Key })
    }

    /// Chooses how a hop logs in. ssh-agent clears the key file; a password is only taken for the last host.
    pub fn set(&mut self, draft: &mut ConnectionDraft, hop_id: Uuid, method: HopAuth) {
        let Some(index) = draft.ssh_hops().iter().position(|hop| hop.id == hop_id) else {
            return;
        };
        let is_last = index + 1 == draft.ssh_hops().len();
        let method = if method == HopAuth::Password && !is_last { HopAuth::Agent } else { method };
        self.methods.insert(hop_id, method);
        if method == HopAuth::Agent {
            draft.ssh_hops_mut()[index].identity_file.clear();
        }
        if is_last {
            draft.ssh_uses_password = method == HopAuth::Password;
        }
    }

    /// Adds an empty jump host in front of `before` (or in front of the last host) and returns its id.
    pub fn add_hop(&mut self, draft: &mut ConnectionDraft, before: Option<Uuid>) -> Uuid {
        let mut hops = draft.ssh_hops().to_vec();
        let index = before.and_then(|id| hops.iter().position(|hop| hop.id == id)).unwrap_or(hops.len().saturating_sub(1));
        let hop = SshHop::default();
        let id = hop.id;
        hops.insert(index, hop);
        draft.set_ssh_hops(hops);
        self.methods.insert(id, HopAuth::Agent);
        self.sync_last_hop_password(draft);
        id
    }

    /// Removes a hop unless it is the only one, and returns the hop to select next.
    pub fn remove_hop(&mut self, draft: &mut ConnectionDraft, hop_id: Uuid) -> Option<Uuid> {
        let mut hops = draft.ssh_hops().to_vec();
        if hops.len() < 2 {
            return None;
        }
        let index = hops.iter().position(|hop| hop.id == hop_id)?;
        hops.remove(index);
        let next = hops[index.min(hops.len() - 1)].id;
        draft.set_ssh_hops(hops);
        self.methods.remove(&hop_id);
        self.sync_last_hop_password(draft);
        Some(next)
    }

    /// Moves the hop at `position` by `step` places when there is room.
    pub fn move_hop(&mut self, draft: &mut ConnectionDraft, position: usize, step: isize) {
        let mut hops = draft.ssh_hops().to_vec();
        let Some(target) = position.checked_add_signed(step).filter(|target| *target < hops.len()) else {
            return;
        };
        if position >= hops.len() {
            return;
        }
        hops.swap(position, target);
        draft.set_ssh_hops(hops);
        self.sync_last_hop_password(draft);
    }

    /// A password only works for the last host; a host that stops being last falls back to ssh-agent.
    fn sync_last_hop_password(&mut self, draft: &mut ConnectionDraft) {
        let hops = draft.ssh_hops().to_vec();
        let Some((last, jump_hosts)) = hops.split_last() else {
            return;
        };
        for hop in jump_hosts {
            if self.methods.get(&hop.id) == Some(&HopAuth::Password) {
                self.methods.insert(hop.id, HopAuth::Agent);
            }
        }
        draft.ssh_uses_password = self.methods.get(&last.id) == Some(&HopAuth::Password);
    }
}

/// Fills the draft's server fields from a pasted URL. The error is the parser's English message.
pub fn apply_url(draft: &mut ConnectionDraft, text: &str) -> Result<(), String> {
    let url = ConnectionUrl::parse(text).map_err(|error| error.message)?;
    draft.apply(&url);
    Ok(())
}

/// A validation message of [`ConnectionDraft::profile`] split into its template and value, so the template
/// can be translated.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ValidationText {
    /// "Port must be a number between 1 and 65535." with the field's name.
    PortRange { field: String },
    /// "Enter the host of jump host 2." with the hop's number.
    JumpHost { number: u64 },
    /// Any other message, translated as it is.
    Plain(String),
}

impl ValidationText {
    pub fn parse(message: &str) -> ValidationText {
        if let Some(field) = message.strip_suffix(" must be a number between 1 and 65535.") {
            return ValidationText::PortRange { field: field.to_string() };
        }
        if let Some(number) = message.strip_prefix("Enter the host of jump host ").and_then(|rest| rest.strip_suffix('.')).and_then(|number| number.parse().ok()) {
            return ValidationText::JumpHost { number };
        }
        ValidationText::Plain(message.to_string())
    }
}

/// `Host` names in `~/.ssh/config` text, without wildcard patterns, sorted and without repeats.
pub fn ssh_config_aliases(text: &str) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for line in text.lines() {
        let mut words = line.split_whitespace();
        let Some(keyword) = words.next() else {
            continue;
        };
        if !keyword.eq_ignore_ascii_case("host") {
            continue;
        }
        for word in words {
            if !word.contains('*') && !word.contains('?') && !word.starts_with('!') {
                names.push(word.to_string());
            }
        }
    }
    names.sort_by(|left, right| super::library::natural_cmp(left, right));
    names.dedup();
    names
}

/// A path with the home directory written as `~`, as the key file field shows it.
pub fn abbreviated_path(path: &std::path::Path, home: Option<&std::path::Path>) -> String {
    match home.and_then(|home| path.strip_prefix(home).ok()) {
        Some(relative) => format!("~/{}", relative.display()),
        None => path.display().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use juiz_core::DatabaseKind;
    use juiz_store::{ConnectionDraft, ConnectionProfile, SshHop, TunnelKind};
    use juiz_tunnel::SshEndpoint;

    use super::{Engine, HopAuth, HopAuths, ValidationText, abbreviated_path, apply_url, ssh_config_aliases};

    fn ssh_draft(hosts: &[&str]) -> ConnectionDraft {
        let mut draft = ConnectionDraft::new(DatabaseKind::PostgreSql);
        draft.tunnel = TunnelKind::Ssh;
        draft.set_ssh_hops(hosts.iter().map(|host| SshHop::new(*host)).collect());
        draft
    }

    #[test]
    fn engines_map_to_kind_and_maria_db() {
        let mut draft = ConnectionDraft::new(DatabaseKind::PostgreSql);
        assert_eq!(Engine::of(&draft), Engine::PostgreSql);
        Engine::MariaDb.apply(&mut draft);
        assert_eq!(draft.kind(), DatabaseKind::MySql);
        assert!(draft.is_maria_db);
        assert_eq!(draft.port_text, "3306");
        assert_eq!(Engine::of(&draft), Engine::MariaDb);
        Engine::MySql.apply(&mut draft);
        assert!(!draft.is_maria_db);
        draft.port_text = "13306".into();
        Engine::PostgreSql.apply(&mut draft);
        assert_eq!(draft.port_text, "13306");
    }

    #[test]
    fn saved_hops_imply_their_login_methods() {
        let mut profile = ConnectionProfile::new("x", DatabaseKind::MySql, "db", "app");
        let jump = SshEndpoint { identity_file: Some("~/.ssh/id".into()), ..SshEndpoint::new("bastion") };
        profile.ssh = Some(SshEndpoint { jump_hosts: vec![jump, SshEndpoint::new("agent-host")], uses_password: true, ..SshEndpoint::new("last") });
        let draft = ConnectionDraft::from_profile(&profile, None, Some("pw"));
        let auths = HopAuths::for_draft(&draft);
        let methods: Vec<HopAuth> = draft.ssh_hops().iter().map(|hop| auths.method(hop)).collect();
        assert_eq!(methods, vec![HopAuth::Key, HopAuth::Agent, HopAuth::Password]);
    }

    #[test]
    fn only_the_last_hop_keeps_a_password() {
        let mut draft = ssh_draft(&["bastion", "db-host"]);
        let mut auths = HopAuths::for_draft(&draft);
        let first = draft.ssh_hops()[0].id;
        let last = draft.ssh_hops()[1].id;
        auths.set(&mut draft, first, HopAuth::Password);
        assert_eq!(auths.method(&draft.ssh_hops()[0]), HopAuth::Agent);
        assert!(!draft.ssh_uses_password);

        auths.set(&mut draft, last, HopAuth::Password);
        assert!(draft.ssh_uses_password);
        auths.move_hop(&mut draft, 1, -1);
        assert_eq!(draft.ssh_hops()[0].id, last);
        assert_eq!(auths.method(&draft.ssh_hops()[0]), HopAuth::Agent);
        assert!(!draft.ssh_uses_password);
    }

    #[test]
    fn agent_clears_the_key_file() {
        let mut draft = ssh_draft(&["bastion"]);
        draft.ssh_hops_mut()[0].identity_file = "~/.ssh/id_ed25519".into();
        let mut auths = HopAuths::for_draft(&draft);
        let id = draft.ssh_hops()[0].id;
        assert_eq!(auths.method(&draft.ssh_hops()[0]), HopAuth::Key);
        auths.set(&mut draft, id, HopAuth::Agent);
        assert!(draft.ssh_hops()[0].identity_file.is_empty());
    }

    #[test]
    fn hops_are_added_before_the_selection_and_removed_down_to_one() {
        let mut draft = ssh_draft(&["db-host"]);
        let mut auths = HopAuths::for_draft(&draft);
        let last = draft.ssh_hops()[0].id;
        auths.set(&mut draft, last, HopAuth::Password);
        let added = auths.add_hop(&mut draft, None);
        assert_eq!(draft.ssh_hops().len(), 2);
        assert_eq!(draft.ssh_hops()[0].id, added);
        assert!(draft.ssh_uses_password);

        let next = auths.remove_hop(&mut draft, last).expect("removed");
        assert_eq!(next, added);
        assert_eq!(draft.ssh_hops().len(), 1);
        assert!(!draft.ssh_uses_password);
        assert!(auths.remove_hop(&mut draft, added).is_none());
        assert_eq!(draft.ssh_hops().len(), 1);
    }

    #[test]
    fn urls_fill_the_server_fields() {
        let mut draft = ConnectionDraft::new(DatabaseKind::MySql);
        apply_url(&mut draft, "mariadb://app:pw@db.internal:3307/shop").expect("parsed");
        assert_eq!(Engine::of(&draft), Engine::MariaDb);
        assert_eq!(draft.host, "db.internal");
        assert_eq!(draft.port_text, "3307");
        assert_eq!(draft.password, "pw");
        assert_eq!(draft.database, "shop");
        assert!(apply_url(&mut draft, "not a url").is_err());
    }

    #[test]
    fn validation_messages_split_for_translation() {
        assert_eq!(ValidationText::parse("SSH port must be a number between 1 and 65535."), ValidationText::PortRange { field: "SSH port".into() });
        assert_eq!(ValidationText::parse("Enter the host of jump host 2."), ValidationText::JumpHost { number: 2 });
        assert_eq!(ValidationText::parse("Enter the database host."), ValidationText::Plain("Enter the database host.".into()));
    }

    #[test]
    fn ssh_config_hosts_skip_patterns() {
        let text = "Host bastion db10 db2\n  User me\nhost *.internal !skip\nMatch all\nHost bastion";
        assert_eq!(ssh_config_aliases(text), vec!["bastion", "db2", "db10"]);
    }

    #[test]
    fn key_paths_use_a_tilde_for_home() {
        assert_eq!(abbreviated_path(Path::new("/Users/me/.ssh/id"), Some(Path::new("/Users/me"))), "~/.ssh/id");
        assert_eq!(abbreviated_path(Path::new("/etc/key"), Some(Path::new("/Users/me"))), "/etc/key");
    }
}
