use std::path::Path;

use juiz_core::{DatabaseKind, TlsMode};
use juiz_tunnel::{SshEndpoint, SsmEndpoint};
use uuid::Uuid;

use crate::files::uuid_string;
use crate::*;

#[cfg(unix)]
fn mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[cfg(not(unix))]
fn mode(_path: &Path) -> u32 {
    0o600
}

mod connection_store_tests {
    use super::*;

    fn store(directory: &tempfile::TempDir) -> ConnectionStore {
        ConnectionStore::new(directory.path().join("juiz-store").join("connections.json"))
    }

    #[test]
    fn returns_empty_list_when_nothing_saved() {
        let directory = tempfile::tempdir().unwrap();

        assert!(store(&directory).load().unwrap().is_empty());
    }

    #[test]
    fn round_trips_profiles_with_owner_only_file() {
        let directory = tempfile::tempdir().unwrap();
        let store = store(&directory);
        let profiles = vec![
            ConnectionProfile::new("local mysql", DatabaseKind::MySql, "127.0.0.1", "root"),
            ConnectionProfile {
                port: 6432,
                database: Some("main".into()),
                tls_mode: TlsMode::VerifyFull,
                tag: Some(ConnectionTag::new("本番", TagColor::Red)),
                is_production: true,
                safe_mode: SafeMode::default_mode(true),
                notes: Some("orders".into()),
                ssh: Some(SshEndpoint {
                    port: Some(2222),
                    username: Some("deploy".into()),
                    identity_file: Some("~/.ssh/id_ed25519".into()),
                    ..SshEndpoint::new("bastion")
                }),
                ..ConnectionProfile::new("prod", DatabaseKind::PostgreSql, "db.internal", "app")
            },
        ];

        store.save(&profiles).unwrap();

        assert_eq!(store.load().unwrap(), profiles);
        assert_eq!(mode(store.file_path()), 0o600);
        let json = std::fs::read_to_string(store.file_path()).unwrap();
        assert!(json.contains(&format!("\"id\": \"{}\"", uuid_string(profiles[1].id))));
        assert!(json.find("\"connections\"").unwrap() < json.find("\"version\": 1").unwrap());
    }

    #[test]
    fn never_writes_passwords() {
        let directory = tempfile::tempdir().unwrap();
        let store = store(&directory);
        store.save(&[ConnectionProfile::new("x", DatabaseKind::MySql, "h", "u")]).unwrap();

        let json = std::fs::read_to_string(store.file_path()).unwrap();

        assert!(!json.to_lowercase().contains("password"));
    }

    #[test]
    fn fills_defaults_for_fields_missing_from_older_files() {
        let directory = tempfile::tempdir().unwrap();
        let store = store(&directory);
        std::fs::create_dir_all(store.file_path().parent().unwrap()).unwrap();
        let id = Uuid::new_v4();
        let json = format!(
            r#"{{"version": 1, "connections": [{{"id": "{}", "name": "old", "kind": "postgresql", "host": "h", "username": "u"}}]}}"#,
            uuid_string(id)
        );
        std::fs::write(store.file_path(), json).unwrap();

        let profile = store.load().unwrap().into_iter().next().unwrap();

        assert_eq!(profile.id, id);
        assert_eq!(profile.port, 5432);
        assert_eq!(profile.tls_mode, TlsMode::Disabled);
        assert_eq!(profile.tag, None);
        assert!(!profile.is_production);
        assert!(!profile.is_maria_db);
        assert_eq!(profile.ssh, None);
    }

    #[test]
    fn refuses_files_from_newer_versions() {
        let directory = tempfile::tempdir().unwrap();
        let store = store(&directory);
        std::fs::create_dir_all(store.file_path().parent().unwrap()).unwrap();
        std::fs::write(store.file_path(), r#"{"version": 99, "connections": [{"unknown": true}]}"#).unwrap();

        assert!(matches!(store.load(), Err(StoreError::UnsupportedVersion(99))));
    }
}

mod connection_profile_tests {
    use super::*;

    #[test]
    fn connects_directly_without_tunnel() {
        let profile = ConnectionProfile {
            database: Some(String::new()),
            ..ConnectionProfile::new("p", DatabaseKind::MySql, "db.example.com", "u")
        };

        let configuration = profile.connection_configuration(Some("pw".into()), None);

        assert_eq!(configuration.host, "db.example.com");
        assert_eq!(configuration.port, 3306);
        assert_eq!(configuration.database, None);
        assert_eq!(configuration.tls_server_name, None);
        assert_eq!(configuration.password.as_deref(), Some("pw"));
    }

    #[test]
    fn connects_to_tunnel_but_verifies_original_host() {
        let profile = ConnectionProfile {
            tls_mode: TlsMode::VerifyFull,
            ssh: Some(SshEndpoint::new("bastion")),
            ..ConnectionProfile::new("p", DatabaseKind::PostgreSql, "db.internal", "u")
        };

        let configuration = profile.connection_configuration(None, Some(41000));

        assert_eq!(configuration.host, "127.0.0.1");
        assert_eq!(configuration.port, 41000);
        assert_eq!(configuration.tls_server_name.as_deref(), Some("db.internal"));
        assert_eq!(configuration.tls_host_name(), Some("db.internal"));
    }

    #[test]
    fn duplicate_gets_new_identity() {
        let profile = ConnectionProfile {
            tag: Some(ConnectionTag::new("stg", TagColor::Orange)),
            ..ConnectionProfile::new("staging", DatabaseKind::MySql, "h", "u")
        };

        let copy = profile.duplicated();

        assert_ne!(copy.id, profile.id);
        assert_eq!(copy.name, "staging copy");
        assert_eq!(copy.tag, Some(ConnectionTag::new("stg", TagColor::Orange)));
    }
}

mod in_memory_password_store_tests {
    use super::*;

    #[test]
    fn stores_and_removes_passwords() {
        let passwords = InMemoryPasswordStore::new();
        let id = Uuid::new_v4();

        passwords.set_database_password(Some("secret"), id).unwrap();
        assert_eq!(passwords.database_password(id).unwrap().as_deref(), Some("secret"));

        passwords.set_database_password(Some(""), id).unwrap();
        assert_eq!(passwords.database_password(id).unwrap(), None);
    }

    #[test]
    fn names_keychain_accounts_like_the_swift_app() {
        let id = Uuid::parse_str("e621e1f8-c36c-495a-93fc-0c247a3e6e5f").unwrap();

        assert_eq!(keychain_account(id, SecretKind::Database), "E621E1F8-C36C-495A-93FC-0C247A3E6E5F");
        assert_eq!(keychain_account(id, SecretKind::Ssh), "E621E1F8-C36C-495A-93FC-0C247A3E6E5F.ssh");
        assert_eq!(KeychainPasswordStore::default().service(), "local.juiz.app");
    }
}

mod connection_draft_tests {
    use super::*;

    #[test]
    fn builds_profile_from_trimmed_fields() {
        let mut draft = ConnectionDraft::new(DatabaseKind::PostgreSql);
        draft.name = "  staging db ".into();
        draft.host = " db.internal ".into();
        draft.username = "app".into();
        draft.database = " ".into();
        draft.tag_name = " stg ".into();
        draft.tag_color = TagColor::Orange;
        draft.set_uses_ssh(true);
        draft.ssh_hop_mut().host = "bastion".into();
        draft.ssh_hop_mut().port_text = "2222".into();

        let profile = draft.profile().unwrap();

        assert_eq!(profile.name, "staging db");
        assert_eq!(profile.host, "db.internal");
        assert_eq!(profile.port, 5432);
        assert_eq!(profile.database, None);
        assert_eq!(profile.ssh, Some(SshEndpoint { port: Some(2222), ..SshEndpoint::new("bastion") }));
        assert_eq!(profile.tag, Some(ConnectionTag::new("stg", TagColor::Orange)));
    }

    #[test]
    fn leaves_the_tag_out_when_it_has_no_name() {
        let mut draft = ConnectionDraft::default();
        draft.name = "x".into();
        draft.username = "u".into();
        draft.tag_name = "  ".into();
        draft.tag_color = TagColor::Red;

        assert_eq!(draft.profile().unwrap().tag, None);
    }

    #[test]
    fn switching_engine_updates_untouched_default_port() {
        let mut draft = ConnectionDraft::new(DatabaseKind::MySql);
        draft.set_kind(DatabaseKind::PostgreSql);
        assert_eq!(draft.port_text, "5432");

        draft.port_text = "6432".into();
        draft.set_kind(DatabaseKind::MySql);
        assert_eq!(draft.port_text, "6432");
    }

    #[test]
    fn rejects_invalid_ports() {
        for port in ["", "0", "70000", "abc"] {
            let mut draft = ConnectionDraft::default();
            draft.name = "x".into();
            draft.username = "u".into();
            draft.port_text = port.into();

            let error = draft.profile().unwrap_err();

            assert_eq!(error.message, "Port must be a number between 1 and 65535.", "port {port:?}");
        }
    }

    #[test]
    fn requires_ssh_host_when_tunnel_is_on() {
        let mut draft = ConnectionDraft::default();
        draft.name = "x".into();
        draft.username = "u".into();
        draft.set_uses_ssh(true);

        assert!(draft.profile().is_err());
    }

    #[test]
    fn round_trips_existing_profile() {
        let profile = ConnectionProfile {
            port: 3307,
            database: Some("main".into()),
            tls_mode: TlsMode::Required,
            tls_ca_file: Some("~/ca.pem".into()),
            is_maria_db: true,
            tag: Some(ConnectionTag::new("prod", TagColor::Purple)),
            is_production: true,
            safe_mode: SafeMode::default_mode(true),
            notes: Some("main shop".into()),
            ssh: Some(SshEndpoint {
                username: Some("deploy".into()),
                identity_file: Some("~/.ssh/id".into()),
                ..SshEndpoint::new("bastion")
            }),
            ..ConnectionProfile::new("prod", DatabaseKind::MySql, "db", "app")
        };

        let draft = ConnectionDraft::from_profile(&profile, Some("pw"), None);

        assert_eq!(draft.profile().unwrap(), profile);
        assert_eq!(draft.password_to_store(), Some("pw"));
    }
}

mod safe_mode_default_tests {
    use super::*;

    #[test]
    fn older_production_files_become_production_without_a_tag() {
        let json = format!(
            r#"{{"id": "{}", "name": "prod", "kind": "mysql", "host": "h", "username": "u", "environment": "production"}}"#,
            uuid_string(Uuid::new_v4())
        );

        let profile: ConnectionProfile = serde_json::from_str(&json).unwrap();

        assert!(profile.is_production);
        assert_eq!(profile.tag, None);
        assert_eq!(profile.safe_mode, SafeMode::ReadOnly);
        assert_eq!(profile.group, None);
        assert_eq!(profile.sort_index, 0);
    }

    #[test]
    fn older_files_with_other_environments_are_not_production() {
        let json = format!(
            r#"{{"id": "{}", "name": "stg", "kind": "mysql", "host": "h", "username": "u", "environment": "staging"}}"#,
            uuid_string(Uuid::new_v4())
        );

        let profile: ConnectionProfile = serde_json::from_str(&json).unwrap();

        assert!(!profile.is_production);
        assert_eq!(profile.tag, None);
        assert_eq!(profile.safe_mode, SafeMode::Off);
    }

    #[test]
    fn saved_files_no_longer_write_the_environment() {
        let profile = ConnectionProfile {
            is_production: true,
            safe_mode: SafeMode::default_mode(true),
            ..ConnectionProfile::new("p", DatabaseKind::MySql, "h", "u")
        };

        let json = serde_json::to_string(&profile).unwrap();

        assert!(!json.contains("environment"));
        assert_eq!(serde_json::from_str::<ConnectionProfile>(&json).unwrap(), profile);
    }

    #[test]
    fn draft_follows_the_production_flag_until_safe_mode_is_chosen() {
        let mut draft = ConnectionDraft::default();
        assert_eq!(draft.safe_mode, SafeMode::Off);

        draft.set_production(true);
        assert_eq!(draft.safe_mode, SafeMode::ReadOnly);

        draft.safe_mode = SafeMode::ConfirmWrites;
        draft.set_production(false);
        assert_eq!(draft.safe_mode, SafeMode::ConfirmWrites);
    }

    #[test]
    fn draft_keeps_group_and_order() {
        let mut draft = ConnectionDraft::default();
        draft.name = "x".into();
        draft.username = "u".into();
        draft.group = "  Client A  ".into();
        draft.sort_index = 4;

        let profile = draft.profile().unwrap();

        assert_eq!(profile.group.as_deref(), Some("Client A"));
        assert_eq!(profile.sort_index, 4);
    }
}

mod tunnel_draft_tests {
    use super::*;

    fn base_draft() -> ConnectionDraft {
        let mut draft = ConnectionDraft::default();
        draft.name = "x".into();
        draft.username = "u".into();
        draft
    }

    #[test]
    fn builds_jump_hosts_from_the_hops_before_the_last() {
        let mut draft = base_draft();
        draft.tunnel = TunnelKind::Ssh;
        draft.set_ssh_hops(vec![
            SshHop {
                port_text: "2222".into(),
                username: "ops".into(),
                identity_file: "~/.ssh/ops".into(),
                ..SshHop::new("bastion")
            },
            SshHop::new("second"),
            SshHop { username: "app".into(), ..SshHop::new("inner") },
        ]);

        let ssh = draft.profile().unwrap().ssh.unwrap();

        assert_eq!(ssh.host, "inner");
        assert_eq!(ssh.username.as_deref(), Some("app"));
        assert_eq!(
            ssh.jump_hosts,
            vec![
                SshEndpoint {
                    port: Some(2222),
                    username: Some("ops".into()),
                    identity_file: Some("~/.ssh/ops".into()),
                    ..SshEndpoint::new("bastion")
                },
                SshEndpoint::new("second"),
            ]
        );
    }

    #[test]
    fn round_trips_hops_through_a_profile() {
        let mut draft = base_draft();
        draft.tunnel = TunnelKind::Ssh;
        draft.set_ssh_hops(vec![SshHop { port_text: "22".into(), ..SshHop::new("bastion") }, SshHop::new("inner")]);
        let profile = draft.profile().unwrap();

        let reopened = ConnectionDraft::from_profile(&profile, None, None);

        assert_eq!(reopened.ssh_hops().iter().map(|hop| hop.host.as_str()).collect::<Vec<_>>(), ["bastion", "inner"]);
        assert_eq!(reopened.ssh_hops().iter().map(|hop| hop.port_text.as_str()).collect::<Vec<_>>(), ["22", ""]);
    }

    #[test]
    fn rejects_a_jump_host_without_a_host() {
        let mut draft = base_draft();
        draft.tunnel = TunnelKind::Ssh;
        draft.set_ssh_hops(vec![SshHop::default(), SshHop::new("inner")]);

        assert_eq!(draft.profile().unwrap_err().message, "Enter the host of jump host 1.");
    }

    #[test]
    fn keeps_at_least_one_hop() {
        let mut draft = base_draft();
        draft.set_ssh_hops(Vec::new());

        assert_eq!(draft.ssh_hops().len(), 1);
        assert!(draft.ssh_hop().host.is_empty());
    }

    #[test]
    fn password_login_drops_key_file_and_keeps_password_separate() {
        let mut draft = base_draft();
        draft.tunnel = TunnelKind::Ssh;
        draft.ssh_hop_mut().host = "bastion".into();
        draft.ssh_hop_mut().identity_file = "~/.ssh/id".into();
        draft.ssh_uses_password = true;
        draft.ssh_password = "pw".into();

        let ssh = draft.profile().unwrap().ssh.unwrap();

        assert!(ssh.uses_password);
        assert_eq!(ssh.identity_file, None);
        assert_eq!(draft.ssh_password_to_store(), Some("pw"));
    }

    #[test]
    fn builds_ssm_relay() {
        let mut draft = base_draft();
        draft.tunnel = TunnelKind::Ssm;
        draft.ssm_target = " i-0123456789abcdef0 ".into();
        draft.ssm_profile = "dev".into();

        let profile = draft.profile().unwrap();

        assert_eq!(profile.ssh, None);
        assert_eq!(
            profile.ssm,
            Some(SsmEndpoint { aws_profile: Some("dev".into()), region: None, ..SsmEndpoint::new("i-0123456789abcdef0") })
        );
        assert!(profile.uses_tunnel());
        assert_eq!(ConnectionDraft::from_profile(&profile, None, None).tunnel, TunnelKind::Ssm);
    }

    #[test]
    fn stores_ssh_passwords_apart_from_database_passwords() {
        let passwords = InMemoryPasswordStore::new();
        let id = Uuid::new_v4();
        passwords.set_database_password(Some("db"), id).unwrap();
        passwords.set_password(Some("ssh"), id, SecretKind::Ssh).unwrap();

        assert_eq!(passwords.database_password(id).unwrap().as_deref(), Some("db"));
        assert_eq!(passwords.password(id, SecretKind::Ssh).unwrap().as_deref(), Some("ssh"));
    }
}

mod query_history_store_tests {
    use std::time::{Duration, SystemTime};

    use super::*;

    #[test]
    fn appends_and_loads_newest_first() {
        let directory = tempfile::tempdir().unwrap();
        let store = QueryHistoryStore::new(directory.path().join("history"));
        let id = Uuid::new_v4();

        store.append(&[QueryHistoryEntry::new("SELECT 1", true)], id).unwrap();
        store
            .append(&[QueryHistoryEntry::new("SELEC 2", false), QueryHistoryEntry::new("SELECT 3", true)], id)
            .unwrap();

        let loaded = store.load(id).unwrap();
        assert_eq!(loaded.iter().map(|entry| entry.sql.as_str()).collect::<Vec<_>>(), ["SELECT 3", "SELEC 2", "SELECT 1"]);
        assert!(!loaded[1].succeeded);
        assert!(store.load(Uuid::new_v4()).unwrap().is_empty());

        let file = directory.path().join("history").join(format!("{}.jsonl", uuid_string(id)));
        assert_eq!(mode(&file), 0o600);

        store.clear(id).unwrap();
        assert!(store.load(id).unwrap().is_empty());
    }

    #[test]
    fn writes_dates_as_the_swift_app_does() {
        let entry = QueryHistoryEntry {
            date: SystemTime::UNIX_EPOCH + Duration::from_millis(1_700_000_000_500),
            duration_milliseconds: Some(12),
            namespace: Some("shop".into()),
            ..QueryHistoryEntry::new("SELECT 1", true)
        };

        let line = serde_json::to_string(&entry).unwrap();

        assert!(line.contains(r#""date":"2023-11-14T22:13:20Z""#));
        assert!(line.contains(&format!(r#""id":"{}""#, uuid_string(entry.id))));
        assert!(line.contains(r#""durationMilliseconds":12"#));

        let swift_line = r#"{"id":"E621E1F8-C36C-495A-93FC-0C247A3E6E5F","date":"2023-11-14T22:13:20Z","sql":"SELECT 1","succeeded":true}"#;
        let decoded: QueryHistoryEntry = serde_json::from_str(swift_line).unwrap();
        assert_eq!(decoded.date, SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000));
        assert_eq!(decoded.duration_milliseconds, None);
        assert_eq!(decoded.namespace, None);
    }

    #[test]
    fn round_trips_query_tabs() {
        let directory = tempfile::tempdir().unwrap();
        let store = QueryTabStore::new(directory.path().join("editors"));
        let id = Uuid::new_v4();

        let fresh = store.load(id);
        assert_eq!(fresh.tabs.len(), 1);
        assert_eq!(fresh.selected_id, Some(fresh.tabs[0].id));

        let second = SavedQueryTab { file_path: Some("/tmp/report.sql".into()), ..SavedQueryTab::new("report") };
        let tabs = [fresh.tabs.clone(), vec![second.clone()]].concat();
        store.save(&QueryTabsDocument::new(tabs, Some(second.id)), id).unwrap();
        store.save_text("SELECT 'こんにちは';\n", second.id, id).unwrap();

        let loaded = store.load(id);
        assert_eq!(
            loaded.tabs.iter().map(|tab| tab.title.as_str()).collect::<Vec<_>>(),
            [fresh.tabs[0].title.as_str(), "report"]
        );
        assert_eq!(loaded.selected_id, Some(second.id));
        assert_eq!(store.text(second.id, id), "SELECT 'こんにちは';\n");
        let text_file =
            directory.path().join("editors").join(uuid_string(id)).join(format!("{}.sql", uuid_string(second.id)));
        assert_eq!(mode(&text_file), 0o600);
        let tabs_json = std::fs::read_to_string(directory.path().join("editors").join(uuid_string(id)).join("tabs.json"))
            .unwrap();
        assert!(tabs_json.contains(&format!("\"selectedID\": \"{}\"", uuid_string(second.id))));

        store.remove_text(second.id, id).unwrap();
        assert!(store.text(second.id, id).is_empty());
    }

    #[test]
    fn turns_the_old_single_editor_into_the_first_tab() {
        let directory = tempfile::tempdir().unwrap();
        let id = Uuid::new_v4();
        std::fs::write(directory.path().join(format!("{}.sql", uuid_string(id))), "SELECT 1;").unwrap();
        let store = QueryTabStore::new(directory.path());

        let document = store.load(id);

        assert_eq!(document.tabs.len(), 1);
        assert_eq!(store.text(document.tabs[0].id, id), "SELECT 1;");
    }
}

mod column_layout_store_tests {
    use std::collections::{BTreeMap, BTreeSet};

    use super::*;

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_string()).collect()
    }

    #[test]
    fn arranges_listed_columns_first() {
        let layout = ColumnLayout { order: strings(&["c", "gone", "a"]), ..ColumnLayout::default() };

        assert_eq!(layout.arranged(&strings(&["a", "b", "c", "d"])), strings(&["c", "a", "b", "d"]));
    }

    #[test]
    fn saves_per_table_and_forgets_empty_layouts() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("layouts").join("layouts.json");
        let key = ColumnLayoutStore::key(Uuid::new_v4(), Some("public"), "users");
        let layout = ColumnLayout {
            order: strings(&["id", "email"]),
            widths: BTreeMap::from([("email".to_string(), 240.0)]),
            hidden: BTreeSet::from(["password_hash".to_string()]),
        };

        ColumnLayoutStore::new(&file).set_layout(layout.clone(), &key).unwrap();

        let reloaded = ColumnLayoutStore::new(&file);
        assert_eq!(reloaded.layout(&key), Some(layout));
        assert_eq!(reloaded.layout(&ColumnLayoutStore::key(Uuid::new_v4(), Some("public"), "users")), None);
        assert_eq!(mode(&file), 0o600);

        reloaded.set_layout(ColumnLayout::default(), &key).unwrap();
        assert_eq!(ColumnLayoutStore::new(&file).layout(&key), None);
    }
}

mod pinned_table_store_tests {
    use std::collections::BTreeSet;

    use super::*;

    #[test]
    fn saves_per_schema_and_forgets_schemas_without_pins() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("pins").join("pinned-tables.json");
        let profile = Uuid::new_v4();
        let key = PinnedTableStore::key(profile, "shop");
        let tables = BTreeSet::from(["orders".to_string(), "users".to_string()]);

        PinnedTableStore::new(&file).set_pinned(tables.clone(), &key).unwrap();

        let reloaded = PinnedTableStore::new(&file);
        assert_eq!(reloaded.pinned(&key), tables);
        assert!(reloaded.pinned(&PinnedTableStore::key(profile, "other")).is_empty());
        assert!(reloaded.pinned(&PinnedTableStore::key(Uuid::new_v4(), "shop")).is_empty());
        assert_eq!(mode(&file), 0o600);

        reloaded.set_pinned(BTreeSet::new(), &key).unwrap();
        assert!(PinnedTableStore::new(&file).pinned(&key).is_empty());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "{}");
    }
}

mod private_file_tests {
    use super::*;

    #[test]
    fn forgetting_a_connection_removes_everything_saved_for_it() {
        let directory = tempfile::tempdir().unwrap();
        let (gone, kept) = (Uuid::new_v4(), Uuid::new_v4());
        let tabs = QueryTabStore::new(directory.path().join("editors"));
        let pins = PinnedTableStore::new(directory.path().join("pins.json"));
        let layouts = ColumnLayoutStore::new(directory.path().join("layouts.json"));
        let layout = ColumnLayout { hidden: ["email".to_string()].into(), ..Default::default() };
        for id in [gone, kept] {
            tabs.save_text("SELECT 1", id, id).unwrap();
            pins.set_pinned(["users".to_string()].into(), &PinnedTableStore::key(id, "shop")).unwrap();
            layouts.set_layout(layout.clone(), &ColumnLayoutStore::key(id, None, "users")).unwrap();
        }
        std::fs::write(tabs.directory().join(format!("{}.sql", uuid_string(gone))), "SELECT 2").unwrap();

        tabs.remove_all(gone).unwrap();
        pins.forget_connection(gone).unwrap();
        layouts.forget_connection(gone).unwrap();
        tabs.remove_all(gone).unwrap();

        assert_eq!(std::fs::read_dir(tabs.directory()).unwrap().count(), 1);
        assert_eq!(tabs.text(kept, kept), "SELECT 1");
        assert!(pins.pinned(&PinnedTableStore::key(gone, "shop")).is_empty());
        assert!(!pins.pinned(&PinnedTableStore::key(kept, "shop")).is_empty());
        assert_eq!(layouts.layout(&ColumnLayoutStore::key(gone, None, "users")), None);
        assert_eq!(layouts.layout(&ColumnLayoutStore::key(kept, None, "users")), Some(layout));
    }

    #[test]
    fn rewrites_saved_sql_in_place() {
        let directory = tempfile::tempdir().unwrap();
        let history = QueryHistoryStore::new(directory.path().join("history"));
        let tabs = QueryTabStore::new(directory.path().join("editors"));
        let (id, tab) = (Uuid::new_v4(), Uuid::new_v4());
        history.append(&[QueryHistoryEntry::new("SELECT 1", true), QueryHistoryEntry::new("old", true)], id).unwrap();
        tabs.save_text("old", tab, id).unwrap();

        let change = |sql: &str| (sql == "old").then(|| "new".to_string());
        history.rewrite_sql(id, change).unwrap();
        tabs.rewrite_text(id, change).unwrap();
        tabs.rewrite_text(Uuid::new_v4(), change).unwrap();

        let entries = history.load(id).unwrap();
        assert_eq!(entries.iter().map(|entry| entry.sql.as_str()).collect::<Vec<_>>(), ["new", "SELECT 1"]);
        assert_eq!(tabs.text(tab, id), "new");
    }

    #[cfg(unix)]
    #[test]
    fn closes_folders_and_files_an_earlier_version_left_open() {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir().unwrap();
        let data = directory.path().join("Juiz");
        let history = data.join("history");
        std::fs::create_dir_all(&history).unwrap();
        std::fs::write(history.join("a.jsonl"), "{}").unwrap();
        for (path, open) in [(data.clone(), 0o755), (history.clone(), 0o755), (history.join("a.jsonl"), 0o644)] {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(open)).unwrap();
        }

        secure_data_directory(&data).unwrap();

        assert_eq!(mode(&data), 0o700);
        assert_eq!(mode(&history), 0o700);
        assert_eq!(mode(&history.join("a.jsonl")), 0o600);
    }

    #[cfg(unix)]
    #[test]
    fn replacing_a_file_keeps_its_permissions_and_links() {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("query.sql");
        let link = directory.path().join("link.sql");
        replace_file(&file, b"SELECT 1").unwrap();
        assert_eq!(mode(&file), 0o600);

        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o640)).unwrap();
        std::os::unix::fs::symlink(&file, &link).unwrap();
        replace_file(&link, b"SELECT 2").unwrap();

        assert!(std::fs::symlink_metadata(&link).unwrap().is_symlink());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "SELECT 2");
        assert_eq!(mode(&file), 0o640);
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 2);
    }
}

mod connection_url_tests {
    use super::*;

    #[test]
    fn reads_a_postgres_url_with_password_and_tls() {
        let url = ConnectionUrl::parse("postgresql://app%40corp:p%40ss@db.internal:6432/shop?sslmode=verify-full").unwrap();

        assert_eq!(url.kind(), DatabaseKind::PostgreSql);
        assert_eq!(url.username, "app@corp");
        assert_eq!(url.password.as_deref(), Some("p@ss"));
        assert_eq!(url.host, "db.internal");
        assert_eq!(url.port, Some(6432));
        assert_eq!(url.database.as_deref(), Some("shop"));
        assert_eq!(url.tls_mode, Some(TlsMode::VerifyFull));
    }

    #[test]
    fn tells_maria_db_from_my_sql() {
        assert!(ConnectionUrl::parse("mariadb://root@127.0.0.1:3307").unwrap().is_maria_db());
        assert!(!ConnectionUrl::parse("mysql://root@127.0.0.1").unwrap().is_maria_db());
        assert_eq!(ConnectionUrl::parse("mysql://root@127.0.0.1").unwrap().kind(), DatabaseKind::MySql);
        assert_eq!(ConnectionUrl::parse("postgres://u@h").unwrap().kind(), DatabaseKind::PostgreSql);
    }

    #[test]
    fn rejects_other_schemes_and_missing_hosts() {
        assert!(ConnectionUrl::parse("https://example.com").is_err());
        assert!(ConnectionUrl::parse("mysql:///db").is_err());
        assert!(ConnectionUrl::parse("not a url").is_err());
    }

    #[test]
    fn writes_the_url_without_the_password() {
        let profile = ConnectionProfile {
            database: Some("shop_production".into()),
            ..ConnectionProfile::new("p", DatabaseKind::PostgreSql, "db-prod-1.internal", "app_rw")
        };

        assert_eq!(profile.connection_url(), "postgresql://app_rw@db-prod-1.internal:5432/shop_production");
        assert_eq!(
            ConnectionUrl::new("mysql", "u", Some("secret".into()), "::1", Some(3306), None).to_string(),
            "mysql://u@[::1]:3306"
        );
    }

    #[test]
    fn fills_a_draft_from_a_url() {
        let mut draft = ConnectionDraft::new(DatabaseKind::PostgreSql);
        draft.database = "old".into();

        draft.apply(&ConnectionUrl::parse("mariadb://root:pw@10.0.0.5/app?ssl-mode=REQUIRED").unwrap());

        assert_eq!(draft.kind(), DatabaseKind::MySql);
        assert!(draft.is_maria_db);
        assert_eq!(draft.host, "10.0.0.5");
        assert_eq!(draft.port_text, "3306");
        assert_eq!(draft.username, "root");
        assert_eq!(draft.password, "pw");
        assert_eq!(draft.database, "app");
        assert_eq!(draft.tls_mode(), TlsMode::Required);
        assert_eq!(draft.connection_url(), "mariadb://root@10.0.0.5:3306/app?ssl-mode=REQUIRED");
    }

    #[test]
    fn never_falls_back_to_plain_text_without_saying_so() {
        for setting in ["sslmode=prefer", "ssl-mode=PREFERRED", "ssl=true", "sslmode=allow"] {
            let url = ConnectionUrl::parse(&format!("postgresql://u@db.example/app?{setting}")).unwrap();
            assert_eq!(url.tls_mode, Some(TlsMode::Required), "{setting}");
        }
        for setting in ["sslmode=requird", "sslmode=verify_full_", "ssl-mode="] {
            assert!(ConnectionUrl::parse(&format!("postgresql://u@db.example/app?{setting}")).is_err(), "{setting}");
        }
    }

    #[test]
    fn copied_urls_keep_the_tls_mode() {
        for (kind, mode) in [
            (DatabaseKind::PostgreSql, TlsMode::Required),
            (DatabaseKind::PostgreSql, TlsMode::VerifyFull),
            (DatabaseKind::MySql, TlsMode::Required),
            (DatabaseKind::MySql, TlsMode::VerifyFull),
        ] {
            let profile = ConnectionProfile { tls_mode: mode, ..ConnectionProfile::new("p", kind, "db.example", "app") };
            assert_eq!(ConnectionUrl::parse(&profile.connection_url()).unwrap().tls_mode, Some(mode));
        }
    }

    #[test]
    fn a_url_for_another_server_drops_the_saved_password() {
        let profile = ConnectionProfile::new("p", DatabaseKind::PostgreSql, "db.example", "app");
        let mut draft = ConnectionDraft::from_profile(&profile, Some("pw"), None);

        draft.apply(&ConnectionUrl::parse("postgresql://app@DB.example/shop").unwrap());
        assert_eq!(draft.password, "pw");

        draft.apply(&ConnectionUrl::parse("postgresql://app@other.example/shop").unwrap());
        assert_eq!(draft.password, "");
    }

    #[test]
    fn new_connections_to_other_computers_verify_the_server() {
        let mut draft = ConnectionDraft::new(DatabaseKind::PostgreSql);
        for local in ["127.0.0.1", "localhost", "::1", "[::1]"] {
            draft.host = local.into();
            assert_eq!(draft.tls_mode(), TlsMode::Disabled, "{local}");
        }
        draft.host = "db.example".into();
        assert_eq!(draft.tls_mode(), TlsMode::VerifyFull);

        draft.set_uses_ssh(true);
        assert_eq!(draft.tls_mode(), TlsMode::Disabled);

        draft.set_uses_ssh(false);
        draft.set_tls_mode(TlsMode::Disabled);
        assert_eq!(draft.tls_mode(), TlsMode::Disabled);
    }

    #[test]
    fn tells_connections_exposed_to_the_network() {
        let profile = ConnectionProfile::new("p", DatabaseKind::MySql, "db.example", "app");
        assert!(profile.is_exposed());
        assert!(!ConnectionProfile { tls_mode: TlsMode::Required, ..profile.clone() }.is_exposed());
        assert!(!ConnectionProfile { ssh: Some(SshEndpoint::new("bastion")), ..profile.clone() }.is_exposed());
        assert!(!ConnectionProfile { host: "127.0.0.1".into(), ..profile }.is_exposed());
    }
}

mod swift_import_tests {
    use super::*;

    const PROD_ID: &str = "7C9E6679-7425-40DE-944B-E07FC1F90AE7";
    const LOCAL_ID: &str = "0F8FAD5B-D9CB-469F-A165-70867728950E";

    const SWIFT_CONNECTIONS: &str = r#"{
  "connections" : [
    {
      "group" : "Client A",
      "host" : "db.internal",
      "id" : "7C9E6679-7425-40DE-944B-E07FC1F90AE7",
      "isMariaDB" : false,
      "isProduction" : true,
      "kind" : "postgresql",
      "name" : "prod",
      "notes" : "orders",
      "port" : 6432,
      "safeMode" : "readOnly",
      "sortIndex" : 2,
      "ssh" : {
        "host" : "bastion",
        "identityFile" : "~\/.ssh\/id_ed25519",
        "jumpHosts" : [
          {
            "host" : "outer",
            "jumpHosts" : [

            ],
            "usesPassword" : false
          }
        ],
        "port" : 2222,
        "usesPassword" : true,
        "username" : "deploy"
      },
      "tag" : {
        "color" : "red",
        "name" : "本番"
      },
      "tlsMode" : "verifyFull",
      "username" : "app"
    },
    {
      "host" : "127.0.0.1",
      "id" : "0F8FAD5B-D9CB-469F-A165-70867728950E",
      "isMariaDB" : true,
      "isProduction" : false,
      "kind" : "mysql",
      "name" : "local",
      "port" : 3307,
      "safeMode" : "off",
      "sortIndex" : 0,
      "ssm" : {
        "awsProfile" : "dev",
        "target" : "i-0123456789abcdef0"
      },
      "tlsMode" : "disabled",
      "username" : "root"
    }
  ],
  "version" : 1
}"#;

    struct Fixture {
        _directory: tempfile::TempDir,
        source: ConnectionStore,
        target: ConnectionStore,
        source_passwords: InMemoryPasswordStore,
        target_passwords: InMemoryPasswordStore,
    }

    fn fixture() -> Fixture {
        let directory = tempfile::tempdir().unwrap();
        let source_file = directory.path().join("Cervus").join("connections.json");
        std::fs::create_dir_all(source_file.parent().unwrap()).unwrap();
        std::fs::write(&source_file, SWIFT_CONNECTIONS).unwrap();
        let source_passwords = InMemoryPasswordStore::new();
        let prod = Uuid::parse_str(PROD_ID).unwrap();
        let local = Uuid::parse_str(LOCAL_ID).unwrap();
        source_passwords.set_password(Some("db-secret"), prod, SecretKind::Database).unwrap();
        source_passwords.set_password(Some("ssh-secret"), prod, SecretKind::Ssh).unwrap();
        source_passwords.set_password(Some("local-secret"), local, SecretKind::Database).unwrap();
        Fixture {
            source: ConnectionStore::new(source_file),
            target: ConnectionStore::new(directory.path().join("Juiz").join("connections.json")),
            _directory: directory,
            source_passwords,
            target_passwords: InMemoryPasswordStore::new(),
        }
    }

    #[test]
    fn copies_connections_folders_tags_order_and_passwords() {
        let fixture = fixture();
        let existing = ConnectionProfile::new("existing", DatabaseKind::MySql, "h", "u");
        fixture.target.save(std::slice::from_ref(&existing)).unwrap();

        let summary = import_connections(
            &fixture.source,
            &fixture.source_passwords,
            &fixture.target,
            &fixture.target_passwords,
        )
        .unwrap();

        assert_eq!(summary, ImportSummary { imported: 2, skipped: 0, passwords_copied: 3, password_errors: Vec::new() });
        let saved = fixture.target.load().unwrap();
        assert_eq!(saved.iter().map(|profile| profile.name.as_str()).collect::<Vec<_>>(), ["existing", "prod", "local"]);
        let prod = &saved[1];
        assert_eq!(uuid_string(prod.id), PROD_ID);
        assert_eq!(prod.group.as_deref(), Some("Client A"));
        assert_eq!(prod.sort_index, 2);
        assert_eq!(prod.tag, Some(ConnectionTag::new("本番", TagColor::Red)));
        assert_eq!(prod.safe_mode, SafeMode::ReadOnly);
        assert_eq!(prod.tls_mode, TlsMode::VerifyFull);
        let ssh = prod.ssh.as_ref().unwrap();
        assert_eq!(ssh.identity_file.as_deref(), Some("~/.ssh/id_ed25519"));
        assert_eq!(ssh.jump_hosts, vec![SshEndpoint::new("outer")]);
        assert!(ssh.uses_password);
        let local = &saved[2];
        assert!(local.is_maria_db);
        assert_eq!(local.ssm.as_ref().and_then(|ssm| ssm.aws_profile.as_deref()), Some("dev"));

        assert_eq!(fixture.target_passwords.database_password(prod.id).unwrap().as_deref(), Some("db-secret"));
        assert_eq!(fixture.target_passwords.password(prod.id, SecretKind::Ssh).unwrap().as_deref(), Some("ssh-secret"));
        assert_eq!(fixture.target_passwords.database_password(local.id).unwrap().as_deref(), Some("local-secret"));
        assert_eq!(fixture.target_passwords.password(local.id, SecretKind::Ssh).unwrap(), None);
    }

    #[test]
    fn leaves_the_swift_app_data_untouched_and_imports_once() {
        let fixture = fixture();

        import_connections(&fixture.source, &fixture.source_passwords, &fixture.target, &fixture.target_passwords)
            .unwrap();
        let again = import_connections(
            &fixture.source,
            &fixture.source_passwords,
            &fixture.target,
            &fixture.target_passwords,
        )
        .unwrap();

        assert_eq!(again, ImportSummary { imported: 0, skipped: 2, passwords_copied: 0, password_errors: Vec::new() });
        assert_eq!(fixture.target.load().unwrap().len(), 2);
        assert_eq!(std::fs::read_to_string(fixture.source.file_path()).unwrap(), SWIFT_CONNECTIONS);
        let prod = Uuid::parse_str(PROD_ID).unwrap();
        assert_eq!(fixture.source_passwords.database_password(prod).unwrap().as_deref(), Some("db-secret"));
        assert_eq!(std::fs::read_dir(fixture.source.file_path().parent().unwrap()).unwrap().count(), 1);
    }

    #[test]
    fn reports_passwords_that_cannot_be_read() {
        struct LockedPasswordStore;

        impl PasswordStore for LockedPasswordStore {
            fn password(&self, _: Uuid, _: SecretKind) -> Result<Option<String>, PasswordStoreError> {
                Err(PasswordStoreError { message: "User interaction is not allowed.".into() })
            }

            fn set_password(&self, _: Option<&str>, _: Uuid, _: SecretKind) -> Result<(), PasswordStoreError> {
                Ok(())
            }
        }
        let fixture = fixture();

        let summary =
            import_connections(&fixture.source, &LockedPasswordStore, &fixture.target, &fixture.target_passwords)
                .unwrap();

        assert_eq!(summary.imported, 2);
        assert_eq!(summary.passwords_copied, 0);
        assert_eq!(summary.password_errors.len(), 4);
        assert_eq!(
            summary.password_errors[0],
            "The database password of \"prod\" was not copied: Keychain error: User interaction is not allowed."
        );
        assert_eq!(fixture.target.load().unwrap().len(), 2);
    }

    #[test]
    fn missing_swift_file_imports_nothing() {
        let fixture = fixture();
        let missing = ConnectionStore::new(fixture.source.file_path().with_file_name("absent.json"));

        let summary =
            import_connections(&missing, &fixture.source_passwords, &fixture.target, &fixture.target_passwords).unwrap();

        assert_eq!(summary, ImportSummary::default());
        assert!(!fixture.target.file_path().exists());
    }
}

mod moving_from_cervus {
    use super::*;

    #[test]
    fn moves_the_directory_and_the_passwords_once() {
        let directory = tempfile::tempdir().unwrap();
        let from = directory.path().join("Cervus-GPUI");
        let to = directory.path().join("Juiz");
        let profile = ConnectionProfile::new("local", DatabaseKind::MySql, "127.0.0.1", "root");
        let without_password = ConnectionProfile::new("no password", DatabaseKind::PostgreSql, "db", "app");
        ConnectionStore::new(from.join("connections.json")).save(&[profile.clone(), without_password.clone()]).unwrap();
        std::fs::write(from.join("settings.json"), "{}").unwrap();
        let old_passwords = InMemoryPasswordStore::new();
        old_passwords.set_password(Some("db-secret"), profile.id, SecretKind::Database).unwrap();
        old_passwords.set_password(Some("ssh-secret"), profile.id, SecretKind::Ssh).unwrap();
        let new_passwords = InMemoryPasswordStore::new();

        let moved = move_from_cervus(&from, &to, &old_passwords, &new_passwords).unwrap();

        assert_eq!(moved, Some(CervusMove { passwords_moved: 2, password_errors: Vec::new() }));
        assert!(!from.exists());
        assert!(to.join("settings.json").exists());
        assert_eq!(ConnectionStore::new(to.join("connections.json")).load().unwrap().len(), 2);
        assert_eq!(new_passwords.password(profile.id, SecretKind::Database).unwrap().as_deref(), Some("db-secret"));
        assert_eq!(new_passwords.password(profile.id, SecretKind::Ssh).unwrap().as_deref(), Some("ssh-secret"));
        assert_eq!(old_passwords.password(profile.id, SecretKind::Database).unwrap(), None);
        assert_eq!(new_passwords.password(without_password.id, SecretKind::Database).unwrap(), None);
        assert_eq!(move_from_cervus(&from, &to, &old_passwords, &new_passwords).unwrap(), None);
    }

    #[test]
    fn leaves_an_existing_juiz_directory_alone() {
        let directory = tempfile::tempdir().unwrap();
        let from = directory.path().join("Cervus-GPUI");
        let to = directory.path().join("Juiz");
        std::fs::create_dir_all(&from).unwrap();
        std::fs::create_dir_all(&to).unwrap();
        let passwords = InMemoryPasswordStore::new();
        assert_eq!(move_from_cervus(&from, &to, &passwords, &passwords).unwrap(), None);
        assert!(from.exists());
        assert_eq!(move_from_cervus(&directory.path().join("missing"), &directory.path().join("new"), &passwords, &passwords).unwrap(), None);
        assert!(!directory.path().join("new").exists());
    }
}
