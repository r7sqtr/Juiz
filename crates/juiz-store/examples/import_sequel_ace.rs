//! Moves Sequel Ace's connection favorites into Juiz, once. A command for the user's own Mac, not part of the app.
//!
//! ```text
//! cargo run -p juiz-store --example import_sequel_ace               # lists what would move; changes nothing
//! cargo run -p juiz-store --example import_sequel_ace -- --write    # moves it
//! ```
//!
//! Favorites are read from Sequel Ace's `Favorites.plist` and their passwords from the login keychain, in the formats
//! of Sequel Ace's source (<https://github.com/Sequel-Ace/Sequel-Ace>). Connections are added to Juiz's
//! `connections.json` with [`import_connections`], and passwords to the keychain service [`KEYCHAIN_SERVICE`], the
//! same way as the import from the Swift app.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{ExitCode, Stdio};
use std::time::SystemTime;

use juiz_core::{DatabaseKind, TlsMode};
use juiz_store::{
    ConnectionDraft, ConnectionProfile, ConnectionStore, ImportSummary, InMemoryPasswordStore, KEYCHAIN_SERVICE,
    KeychainPasswordStore, PasswordStore, SecretKind, SshHop, TagColor, TunnelKind, application_support_directory,
    import_connections,
};
use plist::Value;
use uuid::Uuid;

const USAGE: &str = "\
Moves Sequel Ace's connection favorites into Juiz.

Usage: cargo run -p juiz-store --example import_sequel_ace -- [options]

Without --write, only lists what would be moved, and why some would not. Nothing is changed.

Options:
  --write                 Add the connections to Juiz and copy their passwords. Quit Juiz first.
  --file <path>           Read this Favorites.plist instead of Sequel Ace's own.
  --data-dir <path>       Use this Juiz data directory instead of JUIZ_DATA_DIR or the usual one.
  --test-keychain <path>  For trying the command with made-up data: read Sequel Ace's passwords from this plist
                          (service -> account -> password) instead of the keychain, and keep the passwords given
                          to Juiz in memory only.
  -h, --help              Show this text.
";

/// The keychain's `errSecItemNotFound`.
#[cfg(target_os = "macos")]
const ITEM_NOT_FOUND: i32 = -25_300;

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    let options = Options::parse(std::env::args().skip(1)).map_err(|message| format!("{message}\n\n{USAGE}"))?;
    if options.help {
        print!("{USAGE}");
        return Ok(());
    }
    let file = match &options.file {
        Some(file) => file.clone(),
        None => find_favorites_file()?,
    };
    let data_directory = options
        .data_dir
        .clone()
        .or_else(|| std::env::var_os("JUIZ_DATA_DIR").map(PathBuf::from))
        .unwrap_or_else(application_support_directory);
    let target = ConnectionStore::new(data_directory.join("connections.json"));

    let root = Value::from_file(&file).map_err(|error| format!("Could not read {}: {error}", file.display()))?;
    let favorites = read_favorites(&root).map_err(|message| format!("{}: {message}", file.display()))?;
    let existing = target.load().map_err(|error| format!("Could not read {}: {error}", target.file_path().display()))?;
    let keychain: Box<dyn SequelAceKeychain> = match &options.test_keychain {
        Some(path) => Box::new(TestKeychain::load(path)?),
        None => Box::new(LoginKeychain),
    };
    let entries = plan(&favorites, &existing, keychain.as_ref());

    println!("Sequel Ace favorites: {}", file.display());
    println!("Juiz connections:     {} ({} saved)", target.file_path().display(), existing.len());
    println!();
    print!("{}", report(&entries));
    let importing = entries.iter().filter(|entry| matches!(entry.outcome, Outcome::Import(_))).count();
    println!();
    println!("{importing} to import, {} left out.", entries.len() - importing);
    if importing > 0 {
        println!(
            "Imported connections are MySQL; Sequel Ace does not record MariaDB, so switch the engine in Juiz where \
             needed. TLS is on only where Sequel Ace had \"Require SSL\"."
        );
    }

    if !options.write {
        println!("Nothing was changed. To import, quit Juiz and run this again with --write.");
        return Ok(());
    }
    if importing == 0 {
        println!("Nothing to import.");
        return Ok(());
    }
    match juiz_is_running() {
        Some(true) => {
            return Err("Juiz is running. Quit Juiz, then run this again: \
                        while it runs, it can save its own list over the imported connections."
                .to_string());
        }
        Some(false) => {}
        None => println!("Could not tell whether Juiz is running. Make sure it is quit."),
    }
    let target_passwords: Box<dyn PasswordStore> = match options.test_keychain {
        Some(_) => Box::new(InMemoryPasswordStore::new()),
        None => {
            println!(
                "macOS will ask to allow access to each Sequel Ace password. Choose Allow; \
                 a password you deny is left out and the connection is imported without it."
            );
            Box::new(KeychainPasswordStore::new(KEYCHAIN_SERVICE))
        }
    };
    let written = write(&entries, &target, keychain.as_ref(), target_passwords.as_ref(), SystemTime::now())?;
    println!();
    if let Some(backup) = &written.backup {
        println!("Backed up the previous list to {}", backup.display());
    }
    let summary = &written.summary;
    println!(
        "Imported {} connections and {} passwords into {}.",
        summary.imported,
        summary.passwords_copied,
        target.file_path().display()
    );
    if summary.skipped > 0 {
        println!("{} were already in Juiz and left as they are.", summary.skipped);
    }
    let missing: Vec<&String> = written.unread.iter().chain(&summary.password_errors).collect();
    if !missing.is_empty() {
        println!("Passwords not carried over (enter them in Juiz):");
        for message in missing {
            println!("  - {message}");
        }
    }
    if options.test_keychain.is_some() {
        println!("Test keychain: the passwords given to Juiz were kept in memory only and are gone now.");
    }
    Ok(())
}

/// The command line.
#[derive(Debug, Default, PartialEq, Eq)]
struct Options {
    write: bool,
    file: Option<PathBuf>,
    data_dir: Option<PathBuf>,
    test_keychain: Option<PathBuf>,
    help: bool,
}

impl Options {
    fn parse(arguments: impl IntoIterator<Item = String>) -> Result<Options, String> {
        let mut options = Options::default();
        let mut arguments = arguments.into_iter();
        while let Some(argument) = arguments.next() {
            let slot = match argument.as_str() {
                "--write" => {
                    options.write = true;
                    continue;
                }
                "-h" | "--help" => {
                    options.help = true;
                    continue;
                }
                "--file" => &mut options.file,
                "--data-dir" => &mut options.data_dir,
                "--test-keychain" => &mut options.test_keychain,
                _ => return Err(format!("Unknown option: {argument}")),
            };
            let path = arguments.next().ok_or_else(|| format!("{argument} needs a path."))?;
            *slot = Some(PathBuf::from(path));
        }
        Ok(options)
    }
}

/// Where Sequel Ace keeps its favorites, in the order they are looked for: the release build (sandboxed, so inside
/// its container), a build without the sandbox, and the beta.
fn favorites_file_candidates(home: &Path) -> Vec<PathBuf> {
    let containers = home.join("Library").join("Containers");
    let favorites = |support: PathBuf, app: &str| support.join(app).join("Data").join("Favorites.plist");
    let container_support = |bundle: &str| containers.join(bundle).join("Data").join("Library").join("Application Support");
    vec![
        favorites(container_support("com.sequel-ace.sequel-ace"), "Sequel Ace"),
        favorites(home.join("Library").join("Application Support"), "Sequel Ace"),
        favorites(container_support("com.sequel-ace.sequel-ace-beta"), "Sequel Ace Beta"),
    ]
}

fn find_favorites_file() -> Result<PathBuf, String> {
    let home = dirs::home_dir().ok_or("Could not find the home directory. Pass the file with --file.")?;
    let candidates = favorites_file_candidates(&home);
    let mut found = candidates.iter().filter(|path| path.is_file());
    let Some(first) = found.next() else {
        let searched: Vec<String> = candidates.iter().map(|path| format!("  {}", path.display())).collect();
        return Err(format!(
            "Sequel Ace's favorites were not found. Looked in:\n{}\nPass the file with --file.",
            searched.join("\n")
        ));
    };
    for other in found {
        println!("Also found {} (read it with --file).", other.display());
    }
    Ok(first.clone())
}

/// How a Sequel Ace favorite connects, by the `type` number it is saved with.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ConnectionType {
    #[default]
    TcpIp,
    Socket,
    SshTunnel,
    AwsIam,
    Vault,
}

impl ConnectionType {
    /// Numbers Sequel Ace does not know count as TCP/IP, as in Sequel Ace.
    fn from_raw(raw: i64) -> Self {
        match raw {
            1 => Self::Socket,
            2 => Self::SshTunnel,
            3 => Self::AwsIam,
            4 => Self::Vault,
            _ => Self::TcpIp,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::TcpIp => "TCP/IP",
            Self::Socket => "Socket",
            Self::SshTunnel => "SSH",
            Self::AwsIam => "AWS IAM",
            Self::Vault => "Vault",
        }
    }
}

/// One favorite from `Favorites.plist`, with its values read as leniently as Sequel Ace reads them.
#[derive(Clone, Debug, Default, PartialEq)]
struct Favorite {
    /// The number in its keychain item names; `None` when the favorite has no usable `id`.
    id: Option<i64>,
    name: String,
    /// The groups it is in, outermost first, joined with ` / `; `None` at the top level.
    folder: Option<String>,
    connection_type: ConnectionType,
    host: String,
    user: String,
    port: String,
    database: String,
    socket: String,
    /// `-1` for none, otherwise an index into Sequel Ace's seven colors.
    color_index: i64,
    use_ssl: bool,
    /// An SSL key, certificate or CA file is turned on.
    uses_ssl_files: bool,
    ssh_host: String,
    ssh_user: String,
    ssh_port: String,
    /// The SSH key file, when its checkbox is on and a path is set.
    ssh_key_file: Option<String>,
    ssh_remote_socket_path: String,
}

impl Favorite {
    fn from_dictionary(favorite: &plist::Dictionary, folders: &[String]) -> Self {
        let text = |key: &str| string_value(favorite.get(key));
        let flag = |key: &str| int_value(favorite.get(key), 0) != 0;
        let enabled_path = |flag_key: &str, path_key: &str| {
            Some(text(path_key)).filter(|path| flag(flag_key) && !path.trim().is_empty())
        };
        let ssl_file_keys = [
            ("sslKeyFileLocationEnabled", "sslKeyFileLocation"),
            ("sslCertificateFileLocationEnabled", "sslCertificateFileLocation"),
            ("sslCACertFileLocationEnabled", "sslCACertFileLocation"),
        ];
        Self {
            id: keychain_id(favorite.get("id")),
            name: text("name"),
            folder: if folders.is_empty() { None } else { Some(folders.join(" / ")) },
            connection_type: ConnectionType::from_raw(int_value(favorite.get("type"), 0)),
            host: text("host"),
            user: text("user"),
            port: text("port"),
            database: text("database"),
            socket: text("socket"),
            color_index: int_value(favorite.get("colorIndex"), -1),
            use_ssl: flag("useSSL"),
            uses_ssl_files: ssl_file_keys.iter().any(|(flag_key, path_key)| enabled_path(flag_key, path_key).is_some()),
            ssh_host: text("sshHost"),
            ssh_user: text("sshUser"),
            ssh_port: text("sshPort"),
            ssh_key_file: enabled_path("sshKeyLocationEnabled", "sshKeyLocation"),
            ssh_remote_socket_path: text("sshRemoteSocketPath"),
        }
    }
}

/// The favorites in a `Favorites.plist`, in the order Sequel Ace lists them. A dictionary with both `Name` and
/// `Children` is a group, and its favorites go into a folder named after it; a group inside another becomes
/// `Outer / Inner`.
fn read_favorites(root: &Value) -> Result<Vec<Favorite>, String> {
    let favorites_root = root
        .as_dictionary()
        .and_then(|root| root.get("Favorites Root"))
        .and_then(Value::as_dictionary)
        .ok_or("There is no \"Favorites Root\"; this is not a Sequel Ace favorites file.")?;
    let mut favorites = Vec::new();
    collect_favorites(favorites_root.get("Children"), &[], &mut favorites);
    Ok(favorites)
}

fn collect_favorites(children: Option<&Value>, folders: &[String], favorites: &mut Vec<Favorite>) {
    let nodes = children.and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
    for node in nodes.iter().filter_map(Value::as_dictionary) {
        match (node.get("Name"), node.get("Children")) {
            (Some(name), Some(children)) => {
                let mut inner = folders.to_vec();
                let name = string_value(Some(name)).trim().to_string();
                if !name.is_empty() {
                    inner.push(name);
                }
                collect_favorites(Some(children), &inner, favorites);
            }
            _ => favorites.push(Favorite::from_dictionary(node, folders)),
        }
    }
}

/// Text as Sequel Ace reads it: numbers become their decimal text, anything else is empty.
fn string_value(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Integer(number)) => number.to_string(),
        Some(Value::Real(number)) => number.to_string(),
        Some(Value::Boolean(flag)) => i64::from(*flag).to_string(),
        _ => String::new(),
    }
}

/// A number as Sequel Ace reads it: text counts by its leading digits, and a missing value is `default`.
fn int_value(value: Option<&Value>, default: i64) -> i64 {
    match value {
        Some(Value::String(text)) => long_long_value(text),
        Some(value) => keychain_id(Some(value)).unwrap_or(default),
        None => default,
    }
}

/// The favorite's `id` as it appears in keychain item names: numbers as 64-bit integers, and text by its leading
/// digits. `None` for other values, for which Sequel Ace looks no password up.
fn keychain_id(value: Option<&Value>) -> Option<i64> {
    match value? {
        Value::Integer(number) => number.as_signed().or_else(|| number.as_unsigned().map(|number| number as i64)),
        Value::Real(number) => Some(*number as i64),
        Value::Boolean(flag) => Some(i64::from(*flag)),
        Value::String(text) => Some(long_long_value(text)),
        _ => None,
    }
}

/// `-[NSString longLongValue]`: leading whitespace, an optional sign, then as many digits as there are. 0 when there
/// are none; clamped on overflow.
fn long_long_value(text: &str) -> i64 {
    let trimmed = text.trim_start();
    let (negative, digits) = match trimmed.as_bytes().first() {
        Some(b'-') => (true, &trimmed[1..]),
        Some(b'+') => (false, &trimmed[1..]),
        _ => (false, trimmed),
    };
    digits.bytes().take_while(u8::is_ascii_digit).fold(0_i64, |value, digit| {
        let digit = i64::from(digit - b'0');
        if negative {
            value.saturating_mul(10).saturating_sub(digit)
        } else {
            value.saturating_mul(10).saturating_add(digit)
        }
    })
}

/// A keychain item Sequel Ace saves a password in: a generic password with this service and account.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct KeychainItem {
    service: String,
    account: String,
}

/// The item of a favorite's database password: service `Sequel Ace : <name> (<id>)` and account
/// `<user>@<host>/<database>`, with `localhost` as the host of socket connections. `None` when the name, id, user
/// or host is missing, where Sequel Ace looks nothing up either.
fn database_keychain_item(favorite: &Favorite) -> Option<KeychainItem> {
    let host = if favorite.connection_type == ConnectionType::Socket { "localhost" } else { &favorite.host };
    if favorite.name.is_empty() || favorite.user.is_empty() || host.is_empty() {
        return None;
    }
    Some(KeychainItem {
        service: format!("Sequel Ace : {} ({})", favorite.name, favorite.id?),
        account: format!("{}@{host}/{}", favorite.user, favorite.database),
    })
}

/// The item of a favorite's SSH password: service `Sequel Ace SSHTunnel : <name> (<id>)` and account
/// `<SSH user>@<SSH host>`. `None` when any of them is missing.
fn ssh_keychain_item(favorite: &Favorite) -> Option<KeychainItem> {
    if favorite.name.is_empty() || favorite.ssh_user.is_empty() || favorite.ssh_host.is_empty() {
        return None;
    }
    Some(KeychainItem {
        service: format!("Sequel Ace SSHTunnel : {} ({})", favorite.name, favorite.id?),
        account: format!("{}@{}", favorite.ssh_user, favorite.ssh_host),
    })
}

/// Read access to the passwords Sequel Ace saved.
trait SequelAceKeychain {
    /// Whether the item exists. Asked without reading the password, so macOS does not ask the user.
    fn contains(&self, item: &KeychainItem) -> Result<bool, String>;

    /// The password in the item. macOS asks the user to allow this.
    fn password(&self, item: &KeychainItem) -> Result<Option<String>, String>;
}

/// The login keychain, where Sequel Ace saves passwords.
struct LoginKeychain;

#[cfg(target_os = "macos")]
impl SequelAceKeychain for LoginKeychain {
    fn contains(&self, item: &KeychainItem) -> Result<bool, String> {
        use security_framework::item::{ItemClass, ItemSearchOptions};

        let found = ItemSearchOptions::new()
            .class(ItemClass::generic_password())
            .service(&item.service)
            .account(&item.account)
            .load_attributes(true)
            .search();
        match found {
            Ok(items) => Ok(!items.is_empty()),
            Err(error) if error.code() == ITEM_NOT_FOUND => Ok(false),
            Err(error) => Err(error.to_string()),
        }
    }

    fn password(&self, item: &KeychainItem) -> Result<Option<String>, String> {
        use security_framework::passwords::{PasswordOptions, generic_password};

        match generic_password(PasswordOptions::new_generic_password(&item.service, &item.account)) {
            Ok(bytes) => String::from_utf8(bytes).map(Some).map_err(|_| "The password is not UTF-8 text.".to_string()),
            Err(error) if error.code() == ITEM_NOT_FOUND => Ok(None),
            Err(error) => Err(error.to_string()),
        }
    }
}

#[cfg(not(target_os = "macos"))]
impl SequelAceKeychain for LoginKeychain {
    fn contains(&self, _item: &KeychainItem) -> Result<bool, String> {
        Err("Sequel Ace's passwords are only in the macOS keychain.".to_string())
    }

    fn password(&self, _item: &KeychainItem) -> Result<Option<String>, String> {
        Err("Sequel Ace's passwords are only in the macOS keychain.".to_string())
    }
}

/// Made-up Sequel Ace passwords, for trying the command without the real keychain.
#[derive(Default)]
struct TestKeychain {
    passwords: HashMap<KeychainItem, String>,
}

impl TestKeychain {
    /// Reads a plist dictionary of service -> account -> password.
    fn load(path: &Path) -> Result<Self, String> {
        let value = Value::from_file(path).map_err(|error| format!("Could not read {}: {error}", path.display()))?;
        let services = value.as_dictionary().ok_or_else(|| format!("{} is not a dictionary.", path.display()))?;
        let mut keychain = TestKeychain::default();
        for (service, accounts) in services {
            for (account, password) in accounts.as_dictionary().into_iter().flat_map(plist::Dictionary::iter) {
                if let Some(password) = password.as_string() {
                    keychain.insert(service, account, password);
                }
            }
        }
        Ok(keychain)
    }

    fn insert(&mut self, service: &str, account: &str, password: &str) {
        let item = KeychainItem { service: service.to_string(), account: account.to_string() };
        self.passwords.insert(item, password.to_string());
    }
}

impl SequelAceKeychain for TestKeychain {
    fn contains(&self, item: &KeychainItem) -> Result<bool, String> {
        Ok(self.passwords.contains_key(item))
    }

    fn password(&self, item: &KeychainItem) -> Result<Option<String>, String> {
        Ok(self.passwords.get(item).cloned())
    }
}

/// Whether Sequel Ace has a password saved for a favorite.
#[derive(Clone, Debug, PartialEq, Eq)]
enum SavedPassword {
    /// None is saved, or Sequel Ace would not look one up.
    None,
    Saved(KeychainItem),
    /// The keychain could not be asked.
    Unknown(String),
}

impl SavedPassword {
    fn look_up(keychain: &dyn SequelAceKeychain, item: Option<KeychainItem>) -> Self {
        let Some(item) = item else {
            return Self::None;
        };
        match keychain.contains(&item) {
            Ok(true) => Self::Saved(item),
            Ok(false) => Self::None,
            Err(error) => Self::Unknown(error),
        }
    }

    fn text(&self) -> String {
        match self {
            Self::None => "none".to_string(),
            Self::Saved(_) => "saved".to_string(),
            Self::Unknown(error) => format!("unknown ({error})"),
        }
    }
}

/// A favorite that becomes a Juiz connection.
#[derive(Clone, Debug)]
struct Import {
    profile: ConnectionProfile,
    database_password: SavedPassword,
    ssh_password: SavedPassword,
    /// What does not carry over, or was filled in.
    notes: Vec<String>,
}

/// What happens to one favorite.
#[derive(Clone, Debug)]
enum Outcome {
    Import(Box<Import>),
    /// Left out, for this reason.
    Skip(String),
}

#[derive(Clone, Debug)]
struct Entry {
    favorite: Favorite,
    outcome: Outcome,
}

/// Decides what happens to each favorite, given the connections Juiz already has. Asks the keychain only whether
/// passwords exist.
fn plan(favorites: &[Favorite], existing: &[ConnectionProfile], keychain: &dyn SequelAceKeychain) -> Vec<Entry> {
    let known: HashSet<Uuid> = existing.iter().map(|profile| profile.id).collect();
    let mut last_indexes: HashMap<Option<String>, i64> = HashMap::new();
    favorites
        .iter()
        .map(|favorite| {
            let outcome = match plan_import(favorite, existing, &known, keychain) {
                Ok(mut import) => {
                    let group = import.profile.group.clone();
                    let last = last_indexes.entry(group).or_insert_with_key(|group| last_index_in(existing, group.as_deref()));
                    *last += 1;
                    import.profile.sort_index = *last;
                    Outcome::Import(Box::new(import))
                }
                Err(reason) => Outcome::Skip(reason),
            };
            Entry { favorite: favorite.clone(), outcome }
        })
        .collect()
}

fn plan_import(
    favorite: &Favorite,
    existing: &[ConnectionProfile],
    known: &HashSet<Uuid>,
    keychain: &dyn SequelAceKeychain,
) -> Result<Import, String> {
    if let Some(reason) = unsupported_reason(favorite) {
        return Err(reason.to_string());
    }
    let id = profile_id(favorite);
    if known.contains(&id) {
        return Err("Already in Juiz from an earlier import.".to_string());
    }
    let uses_ssh = favorite.connection_type == ConnectionType::SshTunnel;
    let database_password = SavedPassword::look_up(keychain, database_keychain_item(favorite));
    let ssh_password = if uses_ssh && favorite.ssh_key_file.is_none() {
        SavedPassword::look_up(keychain, ssh_keychain_item(favorite))
    } else {
        SavedPassword::None
    };
    let ssh_uses_password = matches!(ssh_password, SavedPassword::Saved(_));
    let profile = draft(favorite, id, ssh_uses_password).profile().map_err(|error| error.message)?;

    let mut notes = Vec::new();
    if favorite.host.trim().is_empty() {
        notes.push("No host was set; 127.0.0.1 is used, as in Sequel Ace.".to_string());
    }
    if favorite.uses_ssl_files {
        notes.push("The SSL key, certificate and CA files are left out; Juiz encrypts without them.".to_string());
    }
    if let Some(same) = existing.iter().find(|other| same_server(other, &profile)) {
        notes.push(format!("Juiz already has \"{}\" for the same server; this is added beside it.", same.name));
    }
    Ok(Import { profile, database_password, ssh_password, notes })
}

/// Why Juiz cannot take the favorite, if it cannot.
fn unsupported_reason(favorite: &Favorite) -> Option<&'static str> {
    match favorite.connection_type {
        ConnectionType::Socket => Some("Juiz has no socket connections."),
        ConnectionType::AwsIam => Some("Juiz has no AWS IAM authentication."),
        ConnectionType::Vault => Some("Juiz has no Vault authentication."),
        ConnectionType::SshTunnel if !favorite.ssh_remote_socket_path.trim().is_empty() => {
            Some("Juiz cannot reach a socket on the SSH host.")
        }
        ConnectionType::TcpIp | ConnectionType::SshTunnel => None,
    }
}

/// The Juiz id of a favorite: the same on every run, so that a second import finds the connections of the first.
fn profile_id(favorite: &Favorite) -> Uuid {
    let name = match favorite.id {
        Some(id) => format!("sequel-ace:favorite:{id}"),
        None => format!(
            "sequel-ace:favorite:{}/{}/{}@{}:{}/{}",
            favorite.folder.as_deref().unwrap_or_default(),
            favorite.name,
            favorite.user,
            favorite.host,
            favorite.port,
            favorite.database
        ),
    };
    Uuid::new_v5(&Uuid::NAMESPACE_URL, name.as_bytes())
}

/// The connection form filled in from a favorite. Saving it validates it as the form does.
fn draft(favorite: &Favorite, id: Uuid, ssh_uses_password: bool) -> ConnectionDraft {
    let mut draft = ConnectionDraft::new(DatabaseKind::MySql);
    draft.id = id;
    draft.name = favorite.name.clone();
    draft.host = if favorite.host.trim().is_empty() { "127.0.0.1".to_string() } else { favorite.host.clone() };
    if !favorite.port.trim().is_empty() {
        draft.port_text = favorite.port.clone();
    }
    draft.username = favorite.user.clone();
    draft.database = favorite.database.clone();
    draft.set_tls_mode(if favorite.use_ssl { TlsMode::Required } else { TlsMode::Disabled });
    draft.group = favorite.folder.clone().unwrap_or_default();
    if let Some(color) = tag_color(favorite.color_index) {
        draft.tag_name = tag_name(color).to_string();
        draft.tag_color = color;
    }
    if favorite.connection_type == ConnectionType::SshTunnel {
        draft.tunnel = TunnelKind::Ssh;
        draft.set_ssh_hops(vec![SshHop {
            port_text: favorite.ssh_port.clone(),
            username: favorite.ssh_user.clone(),
            identity_file: favorite.ssh_key_file.clone().unwrap_or_default(),
            ..SshHop::new(favorite.ssh_host.clone())
        }]);
        draft.ssh_uses_password = ssh_uses_password;
    }
    draft
}

/// Sequel Ace's seven favorite colors are, in order, red, orange, yellow, green, blue, purple and graphite: Juiz's
/// seven. Other values, such as -1, mean no color.
fn tag_color(color_index: i64) -> Option<TagColor> {
    usize::try_from(color_index).ok().and_then(|index| TagColor::ALL.get(index).copied())
}

/// Sequel Ace's colors have no names, so the tag is named after its color.
fn tag_name(color: TagColor) -> &'static str {
    match color {
        TagColor::Red => "Red",
        TagColor::Orange => "Orange",
        TagColor::Yellow => "Yellow",
        TagColor::Green => "Green",
        TagColor::Blue => "Blue",
        TagColor::Purple => "Purple",
        TagColor::Gray => "Gray",
    }
}

fn last_index_in(profiles: &[ConnectionProfile], group: Option<&str>) -> i64 {
    profiles
        .iter()
        .filter(|profile| profile.group.as_deref() == group)
        .map(|profile| profile.sort_index)
        .max()
        .unwrap_or(-1)
}

fn same_server(left: &ConnectionProfile, right: &ConnectionProfile) -> bool {
    left.kind == right.kind
        && left.host.eq_ignore_ascii_case(&right.host)
        && left.port == right.port
        && left.username == right.username
        && left.database == right.database
        && left.ssh.as_ref().map(|ssh| ssh.host.to_ascii_lowercase())
            == right.ssh.as_ref().map(|ssh| ssh.host.to_ascii_lowercase())
}

/// The list shown to the user. Never contains a password, only whether one is saved.
fn report(entries: &[Entry]) -> String {
    let mut text = String::new();
    for entry in entries {
        let favorite = &entry.favorite;
        match &entry.outcome {
            Outcome::Import(import) => {
                let profile = &import.profile;
                let server =
                    server_text(&profile.username, &profile.host, &profile.port.to_string(), profile.database.as_deref());
                let passwords =
                    format!("database {}, ssh {}", import.database_password.text(), import.ssh_password.text());
                text.push_str(&format!("  + {}\n", profile.name));
                push_line(&mut text, "folder", profile.group.as_deref().unwrap_or("-"));
                push_line(&mut text, "server", &server);
                push_line(&mut text, "ssh", &ssh_text(profile));
                push_line(&mut text, "password", &passwords);
                push_line(&mut text, "tls", if profile.tls_mode == TlsMode::Disabled { "off" } else { "required" });
                push_line(&mut text, "tag", profile.tag.as_ref().map_or("-", |tag| tag.name.as_str()));
                for note in &import.notes {
                    push_line(&mut text, "note", note);
                }
            }
            Outcome::Skip(reason) => {
                let name = if favorite.name.is_empty() { "(no name)" } else { favorite.name.as_str() };
                text.push_str(&format!("  - {name}\n"));
                push_line(&mut text, "folder", favorite.folder.as_deref().unwrap_or("-"));
                push_line(&mut text, "type", favorite.connection_type.label());
                let server = match favorite.connection_type {
                    ConnectionType::Socket => format!("{} via {}", favorite.user, favorite.socket),
                    _ => server_text(&favorite.user, &favorite.host, &favorite.port, Some(&favorite.database)),
                };
                push_line(&mut text, "server", &server);
                if favorite.connection_type == ConnectionType::SshTunnel {
                    push_line(&mut text, "ssh", &format!("{}@{}", favorite.ssh_user, favorite.ssh_host));
                }
                push_line(&mut text, "reason", reason);
            }
        }
    }
    text
}

fn push_line(text: &mut String, label: &str, value: &str) {
    text.push_str(&format!("      {label:<9} {value}\n"));
}

fn server_text(user: &str, host: &str, port: &str, database: Option<&str>) -> String {
    let port = if port.is_empty() { String::new() } else { format!(":{port}") };
    let database = database.filter(|database| !database.is_empty()).map(|database| format!("/{database}"));
    format!("{user}@{host}{port}{}", database.unwrap_or_default())
}

fn ssh_text(profile: &ConnectionProfile) -> String {
    let Some(ssh) = &profile.ssh else {
        return "no".to_string();
    };
    let user = ssh.username.as_deref().map(|user| format!("{user}@")).unwrap_or_default();
    let port = ssh.port.map(|port| format!(":{port}")).unwrap_or_default();
    let login = match (&ssh.identity_file, ssh.uses_password) {
        (_, true) => ", password".to_string(),
        (Some(key), false) => format!(", key {key}"),
        (None, false) => String::new(),
    };
    format!("{user}{}{port}{login}", ssh.host)
}

/// What `--write` did.
#[derive(Debug)]
struct Written {
    summary: ImportSummary,
    /// The copy of the previous `connections.json`, if there was one.
    backup: Option<PathBuf>,
    /// Passwords that could not be read from Sequel Ace's keychain, one message per password.
    unread: Vec<String>,
}

/// Backs up `target`, reads the saved passwords of the favorites to import (macOS asks the user), and adds the
/// connections and passwords to Juiz with [`import_connections`].
fn write(
    entries: &[Entry],
    target: &ConnectionStore,
    keychain: &dyn SequelAceKeychain,
    target_passwords: &dyn PasswordStore,
    now: SystemTime,
) -> Result<Written, String> {
    let imports: Vec<&Import> = entries
        .iter()
        .filter_map(|entry| match &entry.outcome {
            Outcome::Import(import) => Some(import.as_ref()),
            Outcome::Skip(_) => None,
        })
        .collect();
    let backup = back_up(target.file_path(), now)
        .map_err(|error| format!("Could not back up {}: {error}", target.file_path().display()))?;

    let passwords = InMemoryPasswordStore::new();
    let mut unread = Vec::new();
    for import in &imports {
        let profile = &import.profile;
        for (kind, saved) in [(SecretKind::Database, &import.database_password), (SecretKind::Ssh, &import.ssh_password)] {
            let SavedPassword::Saved(item) = saved else {
                continue;
            };
            let what = format!("The {} password of \"{}\"", kind.raw_value(), profile.name);
            match keychain.password(item) {
                Ok(Some(password)) if !password.is_empty() => passwords
                    .set_password(Some(&password), profile.id, kind)
                    .map_err(|error| format!("{what} could not be held: {error}"))?,
                Ok(_) => unread.push(format!("{what} was no longer in the keychain.")),
                Err(error) => unread.push(format!("{what} was not read: {error}")),
            }
        }
    }

    let staging = tempfile::tempdir().map_err(|error| format!("Could not make a temporary directory: {error}"))?;
    let source = ConnectionStore::new(staging.path().join("connections.json"));
    let profiles: Vec<ConnectionProfile> = imports.iter().map(|import| import.profile.clone()).collect();
    source.save(&profiles).map_err(|error| format!("Could not stage the connections: {error}"))?;
    let summary = import_connections(&source, &passwords, target, target_passwords)
        .map_err(|error| format!("Could not save {}: {error}", target.file_path().display()))?;
    Ok(Written { summary, backup, unread })
}

/// Copies `file` next to itself as `<name>.backup-<UTC time>.json`, readable only by the user. `None` when there is
/// no file yet.
fn back_up(file: &Path, now: SystemTime) -> io::Result<Option<PathBuf>> {
    if !file.exists() {
        return Ok(None);
    }
    let stamp = chrono::DateTime::<chrono::Utc>::from(now).format("%Y%m%dT%H%M%SZ");
    let stem = file.file_stem().map(|stem| stem.to_string_lossy().into_owned()).unwrap_or_default();
    let backup = file.with_file_name(format!("{stem}.backup-{stamp}.json"));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut copy = options.open(&backup)?;
    io::copy(&mut std::fs::File::open(file)?, &mut copy)?;
    copy.sync_all()?;
    Ok(Some(backup))
}

/// Whether Juiz is running: a process named `Juiz` (the app) or `juiz` (a development build). `None` when that
/// cannot be told.
fn juiz_is_running() -> Option<bool> {
    let mut running = false;
    for name in ["Juiz", "juiz"] {
        let status = std::process::Command::new("pgrep")
            .args(["-x", name])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .ok()?;
        match status.code() {
            Some(0) => running = true,
            Some(1) => {}
            _ => return None,
        }
    }
    Some(running)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FAVORITES: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>Favorites Root</key>
	<dict>
		<key>Name</key><string>Favorites</string>
		<key>IsExpanded</key><true/>
		<key>Children</key>
		<array>
			<dict>
				<key>id</key><integer>1001</integer>
				<key>name</key><string>local</string>
				<key>type</key><integer>0</integer>
				<key>host</key><string></string>
				<key>port</key><string></string>
				<key>user</key><string>root</string>
				<key>database</key><string></string>
				<key>colorIndex</key><integer>-1</integer>
			</dict>
			<dict>
				<key>Name</key><string>Client A</string>
				<key>IsExpanded</key><false/>
				<key>Children</key>
				<array>
					<dict>
						<key>id</key><integer>2002</integer>
						<key>name</key><string>staging</string>
						<key>type</key><integer>0</integer>
						<key>host</key><string>db.example.com</string>
						<key>port</key><string>3307</string>
						<key>user</key><string>app</string>
						<key>database</key><string>shop</string>
						<key>colorIndex</key><integer>3</integer>
						<key>useSSL</key><integer>1</integer>
						<key>sslCACertFileLocationEnabled</key><integer>1</integer>
						<key>sslCACertFileLocation</key><string>~/ca.pem</string>
					</dict>
					<dict>
						<key>Name</key><string>Production</string>
						<key>Children</key>
						<array>
							<dict>
								<key>id</key><integer>3003</integer>
								<key>name</key><string>prod</string>
								<key>type</key><integer>2</integer>
								<key>host</key><string>10.0.0.5</string>
								<key>port</key><string></string>
								<key>user</key><string>app</string>
								<key>database</key><string>shop</string>
								<key>colorIndex</key><integer>0</integer>
								<key>sshHost</key><string>bastion.example.com</string>
								<key>sshUser</key><string>deploy</string>
								<key>sshPort</key><string>2222</string>
								<key>sshKeyLocationEnabled</key><integer>0</integer>
								<key>sshKeyLocation</key><string>~/.ssh/unused</string>
							</dict>
							<dict>
								<key>id</key><string>4004</string>
								<key>name</key><string>prod replica</string>
								<key>type</key><integer>2</integer>
								<key>host</key><string>10.0.0.6</string>
								<key>user</key><string>reader</string>
								<key>colorIndex</key><integer>6</integer>
								<key>sshHost</key><string>bastion.example.com</string>
								<key>sshUser</key><string>deploy</string>
								<key>sshKeyLocationEnabled</key><integer>1</integer>
								<key>sshKeyLocation</key><string>~/.ssh/id_ed25519</string>
							</dict>
						</array>
					</dict>
				</array>
			</dict>
			<dict>
				<key>id</key><integer>5005</integer>
				<key>name</key><string>socket</string>
				<key>type</key><integer>1</integer>
				<key>socket</key><string>/tmp/mysql.sock</string>
				<key>user</key><string>root</string>
			</dict>
			<dict>
				<key>id</key><integer>6006</integer>
				<key>name</key><string>iam</string>
				<key>type</key><integer>3</integer>
				<key>host</key><string>rds.example.com</string>
				<key>user</key><string>iam</string>
			</dict>
			<dict>
				<key>id</key><integer>7007</integer>
				<key>name</key><string>vault</string>
				<key>type</key><integer>4</integer>
				<key>host</key><string>vault-db.example.com</string>
				<key>user</key><string>v</string>
			</dict>
			<dict>
				<key>id</key><integer>8008</integer>
				<key>name</key><string>remote socket</string>
				<key>type</key><integer>2</integer>
				<key>user</key><string>root</string>
				<key>sshHost</key><string>box.example.com</string>
				<key>sshRemoteSocketPath</key><string>/var/run/mysqld/mysqld.sock</string>
			</dict>
			<dict>
				<key>id</key><integer>9009</integer>
				<key>name</key><string>bad port</string>
				<key>host</key><string>db.example.com</string>
				<key>port</key><string>99999</string>
				<key>user</key><string>app</string>
			</dict>
			<dict>
				<key>id</key><integer>1010</integer>
				<key>name</key><string>no user</string>
				<key>host</key><string>db.example.com</string>
				<key>user</key><string></string>
			</dict>
		</array>
	</dict>
</dict>
</plist>
"#;

    const STAGING_PASSWORD: &str = "staging-made-up-secret";
    const PROD_PASSWORD: &str = "prod-made-up-secret";
    const PROD_SSH_PASSWORD: &str = "ssh-made-up-secret";

    fn favorites() -> Vec<Favorite> {
        read_favorites(&Value::from_reader(io::Cursor::new(FAVORITES)).unwrap()).unwrap()
    }

    fn favorite(name: &str) -> Favorite {
        favorites().into_iter().find(|favorite| favorite.name == name).unwrap()
    }

    fn keychain() -> TestKeychain {
        let mut keychain = TestKeychain::default();
        keychain.insert("Sequel Ace : staging (2002)", "app@db.example.com/shop", STAGING_PASSWORD);
        keychain.insert("Sequel Ace : prod (3003)", "app@10.0.0.5/shop", PROD_PASSWORD);
        keychain.insert("Sequel Ace SSHTunnel : prod (3003)", "deploy@bastion.example.com", PROD_SSH_PASSWORD);
        keychain
    }

    fn import<'a>(entries: &'a [Entry], name: &str) -> &'a Import {
        match &entries.iter().find(|entry| entry.favorite.name == name).unwrap().outcome {
            Outcome::Import(import) => import,
            Outcome::Skip(reason) => panic!("{name} was skipped: {reason}"),
        }
    }

    fn skip_reason<'a>(entries: &'a [Entry], name: &str) -> &'a str {
        match &entries.iter().find(|entry| entry.favorite.name == name).unwrap().outcome {
            Outcome::Skip(reason) => reason,
            Outcome::Import(_) => panic!("{name} was imported"),
        }
    }

    #[test]
    fn names_keychain_items_as_sequel_ace_does() {
        let staging = favorite("staging");
        assert_eq!(
            database_keychain_item(&staging),
            Some(KeychainItem {
                service: "Sequel Ace : staging (2002)".to_string(),
                account: "app@db.example.com/shop".to_string()
            })
        );
        let prod = favorite("prod");
        assert_eq!(
            ssh_keychain_item(&prod),
            Some(KeychainItem {
                service: "Sequel Ace SSHTunnel : prod (3003)".to_string(),
                account: "deploy@bastion.example.com".to_string()
            })
        );
        let replica = favorite("prod replica");
        assert_eq!(database_keychain_item(&replica).unwrap().service, "Sequel Ace : prod replica (4004)");
        assert_eq!(database_keychain_item(&replica).unwrap().account, "reader@10.0.0.6/");
        assert_eq!(database_keychain_item(&favorite("socket")).unwrap().account, "root@localhost/");
    }

    #[test]
    fn looks_no_keychain_item_up_without_name_id_user_or_host() {
        let staging = favorite("staging");
        assert_eq!(database_keychain_item(&Favorite { name: String::new(), ..staging.clone() }), None);
        assert_eq!(database_keychain_item(&Favorite { id: None, ..staging.clone() }), None);
        assert_eq!(database_keychain_item(&Favorite { user: String::new(), ..staging.clone() }), None);
        assert_eq!(database_keychain_item(&Favorite { host: String::new(), ..staging.clone() }), None);
        assert_eq!(database_keychain_item(&favorite("local")), None);
        assert_eq!(ssh_keychain_item(&Favorite { ssh_user: String::new(), ..favorite("prod") }), None);
        assert_eq!(ssh_keychain_item(&staging), None);
    }

    #[test]
    fn reads_ids_like_long_long_value() {
        assert_eq!(long_long_value("42abc"), 42);
        assert_eq!(long_long_value("  -7"), -7);
        assert_eq!(long_long_value("+15"), 15);
        assert_eq!(long_long_value("abc"), 0);
        assert_eq!(long_long_value("99999999999999999999"), i64::MAX);
        assert_eq!(keychain_id(Some(&Value::String("4004".into()))), Some(4004));
        assert_eq!(keychain_id(Some(&Value::Integer((-3_i64).into()))), Some(-3));
        assert_eq!(keychain_id(Some(&Value::Data(vec![1]))), None);
        assert_eq!(keychain_id(None), None);
    }

    #[test]
    fn reads_groups_as_folders_in_order() {
        let favorites = favorites();

        let listed: Vec<(&str, Option<&str>)> =
            favorites.iter().map(|favorite| (favorite.name.as_str(), favorite.folder.as_deref())).collect();
        assert_eq!(
            listed[..4],
            [
                ("local", None),
                ("staging", Some("Client A")),
                ("prod", Some("Client A / Production")),
                ("prod replica", Some("Client A / Production")),
            ]
        );
        assert_eq!(favorites.len(), 10);
        assert!(read_favorites(&Value::Dictionary(plist::Dictionary::new())).is_err());
    }

    #[test]
    fn maps_tcp_favorites_with_defaults_color_and_ssl() {
        let entries = plan(&favorites(), &[], &keychain());

        let local = &import(&entries, "local").profile;
        assert_eq!((local.host.as_str(), local.port, local.username.as_str()), ("127.0.0.1", 3306, "root"));
        assert_eq!(local.kind, DatabaseKind::MySql);
        assert_eq!((local.database.as_deref(), local.group.as_deref(), local.tag.as_ref()), (None, None, None));
        assert_eq!(local.tls_mode, TlsMode::Disabled);
        assert_eq!(import(&entries, "local").database_password, SavedPassword::None);

        let staging = import(&entries, "staging");
        let profile = &staging.profile;
        assert_eq!((profile.host.as_str(), profile.port), ("db.example.com", 3307));
        assert_eq!(profile.database.as_deref(), Some("shop"));
        assert_eq!(profile.group.as_deref(), Some("Client A"));
        assert_eq!(profile.tag.as_ref().map(|tag| (tag.name.as_str(), tag.color)), Some(("Green", TagColor::Green)));
        assert_eq!(profile.tls_mode, TlsMode::Required);
        assert!(profile.ssh.is_none());
        assert!(matches!(staging.database_password, SavedPassword::Saved(_)));
        assert!(staging.notes.iter().any(|note| note.contains("CA files")));
    }

    #[test]
    fn maps_ssh_favorites_with_a_password_or_a_key() {
        let entries = plan(&favorites(), &[], &keychain());

        let prod = import(&entries, "prod");
        let ssh = prod.profile.ssh.as_ref().unwrap();
        assert_eq!((prod.profile.host.as_str(), prod.profile.port), ("10.0.0.5", 3306));
        assert_eq!((ssh.host.as_str(), ssh.port, ssh.username.as_deref()), ("bastion.example.com", Some(2222), Some("deploy")));
        assert!(ssh.uses_password);
        assert_eq!(ssh.identity_file, None);
        assert!(ssh.jump_hosts.is_empty());
        assert!(matches!(prod.ssh_password, SavedPassword::Saved(_)));
        assert_eq!(prod.profile.tag.as_ref().map(|tag| tag.color), Some(TagColor::Red));
        assert_eq!(prod.profile.group.as_deref(), Some("Client A / Production"));

        let replica = import(&entries, "prod replica");
        let ssh = replica.profile.ssh.as_ref().unwrap();
        assert!(!ssh.uses_password);
        assert_eq!(ssh.port, None);
        assert_eq!(ssh.identity_file.as_deref(), Some("~/.ssh/id_ed25519"));
        assert_eq!(replica.ssh_password, SavedPassword::None);
        assert_eq!(replica.database_password, SavedPassword::None);
        assert_eq!(replica.profile.tag.as_ref().map(|tag| (tag.name.as_str(), tag.color)), Some(("Gray", TagColor::Gray)));
    }

    #[test]
    fn leaves_out_what_juiz_cannot_take() {
        let entries = plan(&favorites(), &[], &keychain());

        assert_eq!(skip_reason(&entries, "socket"), "Juiz has no socket connections.");
        assert_eq!(skip_reason(&entries, "iam"), "Juiz has no AWS IAM authentication.");
        assert_eq!(skip_reason(&entries, "vault"), "Juiz has no Vault authentication.");
        assert_eq!(skip_reason(&entries, "remote socket"), "Juiz cannot reach a socket on the SSH host.");
        assert_eq!(skip_reason(&entries, "bad port"), "Port must be a number between 1 and 65535.");
        assert_eq!(skip_reason(&entries, "no user"), "Enter the database user.");
    }

    #[test]
    fn imports_once_after_existing_connections_with_passwords() {
        let directory = tempfile::tempdir().unwrap();
        let target = ConnectionStore::new(directory.path().join("connections.json"));
        let mut existing = ConnectionProfile::new("existing", DatabaseKind::MySql, "db.example.com", "app");
        existing.port = 3307;
        existing.database = Some("shop".to_string());
        existing.group = Some("Client A".to_string());
        existing.sort_index = 4;
        target.save(std::slice::from_ref(&existing)).unwrap();
        let target_passwords = InMemoryPasswordStore::new();
        let entries = plan(&favorites(), &target.load().unwrap(), &keychain());

        let written = write(&entries, &target, &keychain(), &target_passwords, SystemTime::UNIX_EPOCH).unwrap();

        assert_eq!(written.summary.imported, 4);
        assert_eq!(written.summary.passwords_copied, 3);
        assert!(written.summary.password_errors.is_empty() && written.unread.is_empty());
        let backup = written.backup.unwrap();
        assert_eq!(backup.file_name().unwrap(), "connections.backup-19700101T000000Z.json");
        assert_eq!(ConnectionStore::new(&backup).load().unwrap(), vec![existing.clone()]);
        let saved = target.load().unwrap();
        let names: Vec<&str> = saved.iter().map(|profile| profile.name.as_str()).collect();
        assert_eq!(names, ["existing", "local", "staging", "prod", "prod replica"]);
        assert_eq!(saved.iter().map(|profile| profile.sort_index).collect::<Vec<_>>(), [4, 0, 5, 0, 1]);
        let id = |name: &str| saved.iter().find(|profile| profile.name == name).unwrap().id;
        assert_eq!(target_passwords.database_password(id("staging")).unwrap().as_deref(), Some(STAGING_PASSWORD));
        assert_eq!(target_passwords.database_password(id("prod")).unwrap().as_deref(), Some(PROD_PASSWORD));
        assert_eq!(target_passwords.password(id("prod"), SecretKind::Ssh).unwrap().as_deref(), Some(PROD_SSH_PASSWORD));
        assert_eq!(target_passwords.database_password(id("local")).unwrap(), None);
        assert!(import(&entries, "staging").notes.iter().any(|note| note.contains("\"existing\"")));

        let again = plan(&favorites(), &target.load().unwrap(), &keychain());
        assert_eq!(skip_reason(&again, "prod"), "Already in Juiz from an earlier import.");
        assert!(again.iter().all(|entry| matches!(entry.outcome, Outcome::Skip(_))));
    }

    #[test]
    fn imports_without_the_passwords_that_cannot_be_read() {
        struct Refusing;

        impl SequelAceKeychain for Refusing {
            fn contains(&self, _item: &KeychainItem) -> Result<bool, String> {
                Ok(true)
            }

            fn password(&self, _item: &KeychainItem) -> Result<Option<String>, String> {
                Err("User canceled the operation.".to_string())
            }
        }
        let directory = tempfile::tempdir().unwrap();
        let target = ConnectionStore::new(directory.path().join("connections.json"));
        let target_passwords = InMemoryPasswordStore::new();
        let entries = plan(&favorites(), &[], &Refusing);

        let written = write(&entries, &target, &Refusing, &target_passwords, SystemTime::UNIX_EPOCH).unwrap();

        assert_eq!(written.backup, None);
        assert_eq!(written.summary.imported, 4);
        assert_eq!(written.summary.passwords_copied, 0);
        assert_eq!(written.unread.len(), 4);
        assert_eq!(written.unread[0], "The database password of \"staging\" was not read: User canceled the operation.");
        assert_eq!(target.load().unwrap().len(), 4);
    }

    #[test]
    fn report_shows_whether_passwords_are_saved_but_never_the_passwords() {
        let entries = plan(&favorites(), &[], &keychain());

        let text = report(&entries);

        assert!(text.contains("  + prod\n"));
        assert!(text.contains("      server    app@10.0.0.5:3306/shop\n"));
        assert!(text.contains("      ssh       deploy@bastion.example.com:2222, password\n"));
        assert!(text.contains("      password  database saved, ssh saved\n"));
        assert!(text.contains("  - socket\n"));
        assert!(text.contains("      reason    Juiz has no socket connections.\n"));
        for password in [STAGING_PASSWORD, PROD_PASSWORD, PROD_SSH_PASSWORD] {
            assert!(!text.contains(password));
        }
    }

    #[test]
    fn looks_for_the_sandboxed_app_first() {
        let candidates = favorites_file_candidates(Path::new("/Users/someone"));

        assert_eq!(
            candidates,
            [
                PathBuf::from(
                    "/Users/someone/Library/Containers/com.sequel-ace.sequel-ace/Data/Library/Application Support/Sequel Ace/Data/Favorites.plist"
                ),
                PathBuf::from("/Users/someone/Library/Application Support/Sequel Ace/Data/Favorites.plist"),
                PathBuf::from(
                    "/Users/someone/Library/Containers/com.sequel-ace.sequel-ace-beta/Data/Library/Application Support/Sequel Ace Beta/Data/Favorites.plist"
                ),
            ]
        );
    }

    #[test]
    fn parses_options() {
        let parse = |arguments: &[&str]| Options::parse(arguments.iter().map(|argument| argument.to_string()));

        assert_eq!(parse(&[]).unwrap(), Options::default());
        assert_eq!(
            parse(&["--write", "--file", "a.plist", "--data-dir", "dir", "--test-keychain", "k.plist"]).unwrap(),
            Options {
                write: true,
                file: Some("a.plist".into()),
                data_dir: Some("dir".into()),
                test_keychain: Some("k.plist".into()),
                help: false,
            }
        );
        assert!(parse(&["--file"]).is_err());
        assert!(parse(&["--wrte"]).is_err());
    }
}
