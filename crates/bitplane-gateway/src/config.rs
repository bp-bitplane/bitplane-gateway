//! `$BITPLANE_HOME_DIR/.bitplane/gateway/config.toml`: the host list, read
//! once at startup and written only when missing.

use std::path::{Path, PathBuf};

use serde::Deserialize;

pub const DEFAULT_LISTEN: &str = "127.0.0.1:7420";

/// Written when `config.toml` is missing at startup.
pub const DEFAULT_CONFIG: &str = r#"# bpg-server's hosts. Read once at startup: restart the gateway to apply edits.

# listen = "127.0.0.1:7420"

# Web pages allowed to connect, by origin. The Command Center app and requests
# without an Origin (bp, scripts) are always served; the gateway has no auth
# either way.
# allowed_origins = ["http://localhost:5173"]

# A local instance: a daemon on this machine that lives with the gateway.
[hosts.local]
transport = "local"

# A server reached over system ssh, running a daemon you installed there.
# [hosts.server]
# destination = "me@server.example"
# ssh_args = ["-p", "2222"]
# icon = "server"   # the icon cc shows for the host
"#;

#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    pub listen: Option<String>,
    pub allowed_origins: Vec<Origin>,
    pub hosts: Vec<HostEntry>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HostEntry {
    pub id: String,
    pub kind: HostKind,
    /// Passed through to clients, which pick a default when absent.
    pub icon: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum HostKind {
    /// `transport = "local"`: gateway-run; `home_dir` becomes the instance's
    /// `BITPLANE_HOME_DIR`.
    Local { home_dir: Option<PathBuf> },
    /// User-run, reached over system `ssh`.
    Ssh {
        destination: String,
        ssh_args: Vec<String>,
        command: Option<String>,
    },
}

/// The directories the gateway reads and writes.
#[derive(Debug, Clone)]
pub struct Paths {
    /// `BITPLANE_HOME_DIR`, the default home of every local instance.
    pub home: PathBuf,
    pub config: PathBuf,
    /// Holds only the start lock and per-host logs.
    pub state: PathBuf,
    /// Where local instances' daemons are unpacked, one dir per version.
    pub install: PathBuf,
}

impl Paths {
    /// Under `BITPLANE_HOME_DIR` when absolute, else `$HOME`, else the
    /// account database's home, as sessiond resolves it.
    pub fn from_env(env: &dyn Fn(&str) -> Option<String>) -> Self {
        let home = env("BITPLANE_HOME_DIR")
            .filter(|dir| Path::new(dir).is_absolute())
            .or_else(|| env("HOME").filter(|home| !home.is_empty()))
            .map_or_else(home_from_passwd, PathBuf::from);
        Self::under(home)
    }

    pub fn under(home: PathBuf) -> Self {
        let bitplane = home.join(".bitplane");
        Self {
            config: bitplane.join("gateway").join("config.toml"),
            state: bitplane.join("gateway").join("state"),
            install: bitplane.join("bin"),
            home,
        }
    }
}

/// Reads `path`, first writing [`DEFAULT_CONFIG`] there when it is missing.
pub fn load_or_create(path: &Path) -> Result<Config, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            write_default(path).map_err(|error| format!("{}: {error}", path.display()))?;
            DEFAULT_CONFIG.to_string()
        }
        Err(error) => return Err(format!("{}: {error}", path.display())),
    };
    parse(&text).map_err(|error| format!("{}: {error}", path.display()))
}

pub fn parse(text: &str) -> Result<Config, String> {
    let file: ConfigFile = toml::from_str(text).map_err(|error| error.to_string())?;
    let hosts = file
        .hosts
        .into_iter()
        .map(|(id, table)| host_entry(id, table))
        .collect::<Result<_, _>>()?;
    Ok(Config {
        listen: file.listen,
        allowed_origins: origins(file.allowed_origins.iter().map(String::as_str))?,
        hosts,
    })
}

/// Replaces `allowed_origins` when it lists any.
pub const ALLOWED_ORIGINS_ENV: &str = "BPG_ALLOWED_ORIGINS";

/// A web page's origin as a browser sends it in `Origin`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Origin(String);

impl Origin {
    /// Any URL with a host; only its `scheme://host[:port]` counts, without a default port.
    pub fn parse(text: &str) -> Result<Self, String> {
        let invalid = |reason: String| format!("allowed origin {text:?}: {reason}");
        let url = url::Url::parse(text.trim()).map_err(|error| invalid(error.to_string()))?;
        let host = url
            .host_str()
            .filter(|host| !host.is_empty())
            .ok_or_else(|| invalid("has no host".into()))?;
        let port = url
            .port()
            .map(|port| format!(":{port}"))
            .unwrap_or_default();
        Ok(Self(format!("{}://{host}{port}", url.scheme())))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// `BPG_ALLOWED_ORIGINS`, comma-separated; `None` when it lists none.
pub fn origins_from_env(value: &str) -> Result<Option<Vec<Origin>>, String> {
    let entries = value.split(',').filter(|entry| !entry.trim().is_empty());
    let origins = origins(entries).map_err(|error| format!("{ALLOWED_ORIGINS_ENV}: {error}"))?;
    Ok((!origins.is_empty()).then_some(origins))
}

/// The icon names a host's `icon` may take besides `letter-a` … `letter-z`; cc draws these.
pub const HOST_ICONS: &[&str] = &[
    "laptop",
    "monitor",
    "server",
    "boxes",
    "container",
    "cloud",
    "cpu",
    "database",
    "house",
    "terminal",
    "bug",
    "building-complex",
    "bot",
    "folder-network",
    "piggy-bank",
    "ghost",
    "layers",
];

pub fn validate_icon(icon: &str) -> Result<(), String> {
    let letter = icon
        .strip_prefix("letter-")
        .is_some_and(|l| l.len() == 1 && l.chars().all(|c| c.is_ascii_lowercase()));
    if letter || HOST_ICONS.contains(&icon) {
        Ok(())
    } else {
        Err(format!("unknown icon {icon:?}"))
    }
}

/// Saves `icon` as `[hosts.<id>] icon` in the file at `path`, or removes it, leaving the rest of
/// the file as it is on disk.
pub fn set_icon(path: &Path, id: &str, icon: Option<&str>) -> Result<(), String> {
    let in_file = |error: &dyn std::fmt::Display| format!("{}: {error}", path.display());
    let text = std::fs::read_to_string(path).map_err(|error| in_file(&error))?;
    let mut doc: toml_edit::DocumentMut = text.parse().map_err(|error| in_file(&error))?;
    let host = doc
        .get_mut("hosts")
        .and_then(|hosts| hosts.as_table_like_mut())
        .and_then(|hosts| hosts.get_mut(id))
        .and_then(|host| host.as_table_like_mut())
        .ok_or_else(|| format!("host `{id}` isn't in config.toml any more"))?;
    match icon {
        Some(icon) => {
            host.insert("icon", toml_edit::value(icon));
        }
        None => {
            host.remove("icon");
        }
    }
    let temp = path.with_extension("toml.tmp");
    std::fs::write(&temp, doc.to_string()).map_err(|error| in_file(&error))?;
    std::fs::rename(&temp, path).map_err(|error| in_file(&error))
}

/// Host ids: `[a-z0-9][a-z0-9._-]*`, at most 64 characters.
pub fn validate_host_id(id: &str) -> Result<(), String> {
    let mut chars = id.chars();
    let valid = chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && chars
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-'))
        && id.len() <= 64;
    if valid {
        Ok(())
    } else {
        Err(format!(
            "host id {id:?}: use [a-z0-9][a-z0-9._-]*, at most 64 characters"
        ))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfigFile {
    listen: Option<String>,
    #[serde(default)]
    allowed_origins: Vec<String>,
    #[serde(default)]
    hosts: toml::map::Map<String, toml::Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LocalTable {
    #[allow(dead_code)]
    transport: String,
    home_dir: Option<PathBuf>,
    #[allow(dead_code)]
    icon: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SshTable {
    #[allow(dead_code)]
    transport: Option<String>,
    destination: String,
    #[serde(default)]
    ssh_args: Vec<String>,
    command: Option<String>,
    #[allow(dead_code)]
    icon: Option<String>,
}

fn host_entry(id: String, table: toml::Value) -> Result<HostEntry, String> {
    validate_host_id(&id)?;
    let in_host = |error: toml::de::Error| format!("[hosts.{id}]: {}", error.message());
    let icon = match table.get("icon") {
        None => None,
        Some(toml::Value::String(icon)) => Some(icon.clone()),
        Some(_) => return Err(format!("[hosts.{id}]: icon must be a string")),
    };
    let kind = match table.get("transport").map(|value| value.as_str()) {
        Some(Some("local")) => {
            let local: LocalTable = table.try_into().map_err(in_host)?;
            if let Some(home_dir) = &local.home_dir
                && !home_dir.is_absolute()
            {
                return Err(format!("[hosts.{id}]: home_dir must be an absolute path"));
            }
            HostKind::Local {
                home_dir: local.home_dir,
            }
        }
        None | Some(Some("system")) => {
            let ssh: SshTable = table.try_into().map_err(in_host)?;
            HostKind::Ssh {
                destination: ssh.destination,
                ssh_args: ssh.ssh_args,
                command: ssh.command,
            }
        }
        Some(Some(other)) => return Err(format!("[hosts.{id}]: unsupported transport {other:?}")),
        Some(None) => return Err(format!("[hosts.{id}]: transport must be a string")),
    };
    Ok(HostEntry { id, kind, icon })
}

/// Created exclusively, so a racing gateway never overwrites a user's file.
fn write_default(path: &Path) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
    {
        Ok(mut file) => file.write_all(DEFAULT_CONFIG.as_bytes()),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error),
    }
}

/// The account database's home for this uid, `/` when it has none.
fn home_from_passwd() -> PathBuf {
    // SAFETY: getpwuid returns a pointer into static storage or null; the
    // string is copied out before anything else can call it.
    unsafe {
        let entry = libc::getpwuid(libc::getuid());
        if entry.is_null() || (*entry).pw_dir.is_null() {
            return PathBuf::from("/");
        }
        std::ffi::CStr::from_ptr((*entry).pw_dir)
            .to_str()
            .ok()
            .filter(|dir| !dir.is_empty())
            .map_or_else(|| PathBuf::from("/"), PathBuf::from)
    }
}

fn origins<'a>(entries: impl IntoIterator<Item = &'a str>) -> Result<Vec<Origin>, String> {
    entries.into_iter().map(Origin::parse).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setting_an_icon_changes_only_that_key() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let before = "# my hosts\n[hosts.work]\ntransport = \"local\" # here\n\n[hosts.box]\ndestination = \"me@box\"\nicon = \"cpu\"\n";
        std::fs::write(&path, before).unwrap();

        set_icon(&path, "work", Some("bug")).unwrap();
        set_icon(&path, "box", None).unwrap();

        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "# my hosts\n[hosts.work]\ntransport = \"local\" # here\nicon = \"bug\"\n\n[hosts.box]\ndestination = \"me@box\"\n"
        );
    }

    #[test]
    fn setting_an_icon_on_a_host_gone_from_the_file_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[hosts.work]\ntransport = \"local\"\n").unwrap();

        let error = set_icon(&path, "box", Some("bug")).unwrap_err();

        assert_eq!(error, "host `box` isn't in config.toml any more");
    }

    #[test]
    fn icons_are_the_known_names_and_single_letters() {
        for icon in ["server", "folder-network", "letter-a", "letter-z"] {
            assert_eq!(validate_icon(icon), Ok(()), "{icon}");
        }
        for icon in ["", "rocket", "letter-", "letter-ab", "letter-A", "letter-1"] {
            assert!(validate_icon(icon).is_err(), "{icon}");
        }
    }

    #[test]
    fn the_default_config_lists_one_local_instance() {
        let config = parse(DEFAULT_CONFIG).unwrap();
        assert_eq!(config.listen, None);
        assert_eq!(config.allowed_origins, Vec::<Origin>::new());
        assert_eq!(
            config.hosts,
            vec![HostEntry {
                id: "local".into(),
                kind: HostKind::Local { home_dir: None },
                icon: None,
            }]
        );
    }

    #[test]
    fn local_and_ssh_entries_parse() {
        let config = parse(
            r#"
            [hosts.work]
            transport = "local"
            home_dir = "/scoped"
            icon = "boxes"
            [hosts.box]
            destination = "me@box"
            ssh_args = ["-p", "2222"]
            "#,
        )
        .unwrap();
        assert!(config.hosts.contains(&HostEntry {
            id: "work".into(),
            kind: HostKind::Local {
                home_dir: Some("/scoped".into())
            },
            icon: Some("boxes".into()),
        }));
        assert!(config.hosts.contains(&HostEntry {
            id: "box".into(),
            kind: HostKind::Ssh {
                destination: "me@box".into(),
                ssh_args: vec!["-p".into(), "2222".into()],
                command: None,
            },
            icon: None,
        }));
    }

    #[test]
    fn bad_entries_are_refused_with_their_host() {
        for (toml, needle) in [
            ("[hosts.a]\ntransport = \"mosh\"", "unsupported transport"),
            ("[hosts.Bad]\ntransport = \"local\"", "host id"),
            (
                "[hosts.a]\ntransport = \"local\"\nhome_dir = \"rel\"",
                "absolute",
            ),
            (
                "[hosts.a]\ntransport = \"local\"\nicon = 3",
                "icon must be a string",
            ),
            (
                "[hosts.a]\ntransport = \"local\"\ndestination = \"x\"",
                "[hosts.a]",
            ),
            ("[hosts.a]\nssh_args = []", "[hosts.a]"),
            ("listen = [not toml", "listen"),
        ] {
            let error = parse(toml).unwrap_err();
            assert!(error.contains(needle), "{toml}: {error}");
        }
    }

    #[test]
    fn allowed_origins_keep_only_what_a_browser_sends() {
        let config = parse(
            "allowed_origins = [\" http://Localhost:5173/app \", \"https://x:443\", \"tauri://localhost\", \"http://[::1]:80\"]",
        )
        .unwrap();
        assert_eq!(
            config
                .allowed_origins
                .iter()
                .map(Origin::as_str)
                .collect::<Vec<_>>(),
            vec![
                "http://localhost:5173",
                "https://x",
                "tauri://localhost",
                "http://[::1]"
            ]
        );
        for origin in ["", "*", "null", "localhost:5173", "http://", "file:///tmp"] {
            assert!(Origin::parse(origin).is_err(), "{origin:?}");
        }
    }

    #[test]
    fn the_environment_lists_origins_by_comma() {
        let origins = origins_from_env(" http://a:1 ,http://b:2,")
            .unwrap()
            .unwrap();
        assert_eq!(
            origins.iter().map(Origin::as_str).collect::<Vec<_>>(),
            vec!["http://a:1", "http://b:2"]
        );
        assert_eq!(origins_from_env("").unwrap(), None);
        assert_eq!(origins_from_env(" , ").unwrap(), None);
        let error = origins_from_env("not a url").unwrap_err();
        assert!(error.starts_with("BPG_ALLOWED_ORIGINS"), "{error}");
    }

    #[test]
    fn a_missing_file_is_created_and_an_existing_one_never_rewritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("gateway/config.toml");
        load_or_create(&path).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), DEFAULT_CONFIG);
        std::fs::write(&path, "").unwrap();
        assert_eq!(load_or_create(&path).unwrap().hosts, vec![]);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "");
    }

    #[test]
    fn everything_lives_under_the_bitplane_home_dir() {
        let env = |name: &str| match name {
            "BITPLANE_HOME_DIR" => Some("/scoped".to_string()),
            "HOME" => Some("/h".to_string()),
            _ => None,
        };
        let paths = Paths::from_env(&env);
        assert_eq!(
            paths.config,
            Path::new("/scoped/.bitplane/gateway/config.toml")
        );
        assert_eq!(paths.state, Path::new("/scoped/.bitplane/gateway/state"));
        assert_eq!(paths.install, Path::new("/scoped/.bitplane/bin"));
    }

    #[test]
    fn the_home_falls_back_from_a_relative_bitplane_home_dir_to_home_to_the_account() {
        let relative = |name: &str| match name {
            "BITPLANE_HOME_DIR" => Some("rel".to_string()),
            "HOME" => Some("/h".to_string()),
            _ => None,
        };
        assert_eq!(Paths::from_env(&relative).home, Path::new("/h"));
        let unset = Paths::from_env(&|_: &str| None);
        assert_eq!(unset.home, home_from_passwd());
        assert!(unset.home.is_absolute());
    }
}
