//! The servers this client links to, each kept as an environment under a
//! name: the local server, found in its state folder, and every remote one it
//! paired with, by address and key.

pub mod command;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use adroit_link::{Connection, Fingerprint, Identity};
use serde::{Deserialize, Serialize};

/// The environment of the server on this machine, used when none is named.
pub const LOCAL: &str = "local";

/// Names the environment a command links to when it names none with `--env`.
pub const ENV_VAR: &str = "ADROIT_ENV";

/// The port a server listens on unless its address names another.
pub const DEFAULT_PORT: u16 = 7413;

/// Where this client keeps its own key and the servers it knows.
#[derive(Debug, Clone)]
pub struct Places {
    pub key: PathBuf,
    pub environments: PathBuf,
    /// The local server's state folder, where its key and socket are.
    pub local: PathBuf,
}

impl Places {
    /// As this user's folders say.
    pub fn of_user() -> Self {
        use adroit_model::paths;
        Self {
            key: paths::state_dir()
                .join("adroit")
                .join("cli")
                .join("client.key"),
            environments: paths::config_dir().join("cli").join("environments.toml"),
            local: paths::remote_dir(&paths::instance_state()),
        }
    }

    pub fn identity(&self) -> Result<Identity, String> {
        Identity::load_or_create(&self.key).map_err(|e| {
            format!(
                "cannot keep this client's key at {}: {e}",
                self.key.display()
            )
        })
    }
}

/// A remote server, as this client paired with it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Remote {
    pub address: String,
    pub server: Fingerprint,
}

/// Where a command links to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Environment {
    /// The server on this machine, whose state folder is this.
    Local(PathBuf),
    Remote(Remote),
}

/// The remote servers this client knows, by name.
#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Environments {
    #[serde(default)]
    pub environments: BTreeMap<String, Remote>,
}

impl Environments {
    pub fn load(path: &Path) -> Result<Self, String> {
        match std::fs::read_to_string(path) {
            Ok(text) => toml::from_str(&text).map_err(|e| format!("{}: {e}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(format!("cannot read {}: {e}", path.display())),
        }
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        let failed = |e: std::io::Error| format!("cannot write {}: {e}", path.display());
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(failed)?;
        }
        let text = toml::to_string(self).map_err(|e| e.to_string())?;
        let temporary = path.with_extension("toml.new");
        std::fs::write(&temporary, text).map_err(failed)?;
        std::fs::rename(&temporary, path).map_err(failed)
    }
}

/// The environment `name` names, else the one `$ADROIT_ENV` names, else the
/// local one.
pub fn chosen(name: Option<&str>, places: &Places) -> Result<Environment, String> {
    let named = name
        .map(str::to_string)
        .or_else(|| std::env::var(ENV_VAR).ok().filter(|n| !n.is_empty()));
    match named.as_deref() {
        None | Some(LOCAL) => Ok(Environment::Local(places.local.clone())),
        Some(name) => Environments::load(&places.environments)?
            .environments
            .remove(name)
            .map(Environment::Remote)
            .ok_or_else(|| {
                format!(
                    "no environment is named {name:?}; pair one with `adroit env pair <address>`"
                )
            }),
    }
}

/// Whether `name` may name an environment: one this client can write in its
/// configuration and type on a command line alike.
pub fn is_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// `address` with the port the server listens on unless it names another.
pub fn with_port(address: &str) -> String {
    if address.parse::<std::net::SocketAddr>().is_ok() {
        return address.to_string();
    }
    if address.parse::<std::net::Ipv6Addr>().is_ok() {
        return format!("[{address}]:{DEFAULT_PORT}");
    }
    match address.rsplit_once(':') {
        Some((host, port)) if !host.contains(':') && port.parse::<u16>().is_ok() => {
            address.to_string()
        }
        _ => format!("{address}:{DEFAULT_PORT}"),
    }
}

/// The name an environment paired at `address` takes unless given another:
/// its host.
pub fn name_for(address: &str) -> String {
    let host = match address.rsplit_once(':') {
        Some((host, port)) if port.parse::<u16>().is_ok() => host,
        _ => address,
    };
    host.trim_start_matches('[')
        .trim_end_matches(']')
        .to_string()
}

/// A link to the server of `environment`, as the client `identity`.
pub async fn connect(environment: &Environment, identity: &Identity) -> Result<Connection, String> {
    match environment {
        Environment::Local(dir) => connect_local(dir, identity).await,
        Environment::Remote(remote) => {
            let stream = tokio::net::TcpStream::connect(&remote.address)
                .await
                .map_err(|e| format!("cannot reach the server at {}: {e}", remote.address))?;
            let (read, write) = adroit_link::byte_stream(stream);
            adroit_link::connect(read, write, identity, remote.server)
                .await
                .map_err(|e| format!("cannot link to the server at {}: {e}", remote.address))
        }
    }
}

#[cfg(unix)]
async fn connect_local(dir: &Path, identity: &Identity) -> Result<Connection, String> {
    let server = adroit_link::local::server_in(dir).map_err(|e| {
        format!(
            "no server runs on this machine (cannot read its key in {}: {e}); start Adroit Server, or name another environment with --env",
            dir.display()
        )
    })?;
    let socket = dir.join(adroit_link::local::SOCKET_FILE);
    let stream = tokio::net::UnixStream::connect(&socket)
        .await
        .map_err(|e| {
            format!(
                "the server on this machine cannot be reached at {}: {e}",
                socket.display()
            )
        })?;
    let (read, write) = adroit_link::byte_stream(stream);
    adroit_link::connect(read, write, identity, server)
        .await
        .map_err(|e| format!("cannot link to the server on this machine: {e}"))
}

#[cfg(not(unix))]
async fn connect_local(_: &Path, _: &Identity) -> Result<Connection, String> {
    Err("the server on this machine is reached over a Unix socket, which this system lacks; name a paired environment with --env".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn places(dir: &Path) -> Places {
        Places {
            key: dir.join("state/client.key"),
            environments: dir.join("config/environments.toml"),
            local: dir.join("server"),
        }
    }

    #[test]
    fn an_address_without_a_port_takes_the_server_s_own() {
        assert_eq!(with_port("work-mac"), "work-mac:7413");
        assert_eq!(with_port("work-mac:9000"), "work-mac:9000");
        assert_eq!(with_port("10.0.0.2"), "10.0.0.2:7413");
        assert_eq!(with_port("10.0.0.2:9000"), "10.0.0.2:9000");
        assert_eq!(with_port("::1"), "[::1]:7413");
        assert_eq!(with_port("[::1]:9000"), "[::1]:9000");
    }

    #[test]
    fn a_paired_environment_is_named_after_its_host() {
        assert_eq!(name_for("work-mac:7413"), "work-mac");
        assert_eq!(name_for("work-mac.tailnet"), "work-mac.tailnet");
        assert_eq!(name_for("[::1]:7413"), "::1");
    }

    #[test]
    fn a_name_is_what_a_command_line_and_the_configuration_both_take() {
        assert!(is_name("work-mac.tailnet_2"));
        assert!(!is_name(""));
        assert!(!is_name("a b"));
        assert!(!is_name("a/b"));
        assert!(!is_name(&"a".repeat(65)));
    }

    #[test]
    fn environments_are_kept_as_written_and_read_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cli/environments.toml");
        assert_eq!(Environments::load(&path).unwrap(), Environments::default());
        let mut kept = Environments::default();
        kept.environments.insert(
            "work".into(),
            Remote {
                address: "work:7413".into(),
                server: Identity::generate().fingerprint(),
            },
        );
        kept.save(&path).unwrap();
        assert_eq!(Environments::load(&path).unwrap(), kept);
    }

    #[test]
    fn the_local_server_is_linked_to_unless_another_is_named() {
        let dir = tempfile::tempdir().unwrap();
        let places = places(dir.path());
        let local = Environment::Local(places.local.clone());
        assert_eq!(chosen(Some(LOCAL), &places).unwrap(), local);
        let refused = chosen(Some("work"), &places).unwrap_err();
        assert!(refused.contains("adroit env pair"), "{refused}");

        let remote = Remote {
            address: "work:7413".into(),
            server: Identity::generate().fingerprint(),
        };
        let mut kept = Environments::default();
        kept.environments.insert("work".into(), remote.clone());
        kept.save(&places.environments).unwrap();
        assert_eq!(
            chosen(Some("work"), &places).unwrap(),
            Environment::Remote(remote)
        );
    }
}
