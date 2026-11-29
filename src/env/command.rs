//! `adroit env …`: the environments this client knows, pairing with a server
//! to add one, and forgetting one.

use adroit_link::{PairError, PairingCode};

use super::{Environments, LOCAL, Places, Remote, is_name, name_for, with_port};

pub const USAGE: &str = "usage: adroit env list [--json]\n       adroit env pair <address> [--name <name>] [--as <client name>]\n       adroit env forget <name>";

#[derive(Debug, PartialEq, Eq)]
pub enum Asked {
    List {
        json: bool,
    },
    Pair {
        address: String,
        name: Option<String>,
        client: Option<String>,
    },
    Forget {
        name: String,
    },
}

pub fn parse(args: &[String]) -> Option<Asked> {
    let (operation, rest) = args.split_first()?;
    match (operation.as_str(), rest) {
        ("list", []) => Some(Asked::List { json: false }),
        ("list", [json]) if json == "--json" => Some(Asked::List { json: true }),
        ("forget", [name]) => Some(Asked::Forget { name: name.clone() }),
        ("pair", [address, options @ ..]) if !address.starts_with('-') => {
            let (mut name, mut client) = (None, None);
            let mut options = options.iter();
            while let Some(option) = options.next() {
                match option.as_str() {
                    "--name" if name.is_none() => name = Some(options.next()?.clone()),
                    "--as" if client.is_none() => client = Some(options.next()?.clone()),
                    _ => return None,
                }
            }
            Some(Asked::Pair {
                address: address.clone(),
                name,
                client,
            })
        }
        _ => None,
    }
}

/// What `adroit env list` prints: the local environment, then each paired
/// one by name.
pub fn listed(places: &Places, kept: &Environments, json: bool) -> String {
    if json {
        let remote: Vec<_> = kept
            .environments
            .iter()
            .map(|(name, remote)| {
                serde_json::json!({
                    "name": name,
                    "address": remote.address,
                    "server": remote.server,
                })
            })
            .collect();
        let local = serde_json::json!({"name": LOCAL, "state": places.local});
        return serde_json::Value::Array(std::iter::once(local).chain(remote).collect())
            .to_string();
    }
    std::iter::once(format!("{LOCAL}\t{}", places.local.display()))
        .chain(
            kept.environments
                .iter()
                .map(|(name, remote)| format!("{name}\t{}\t{}", remote.address, remote.server)),
        )
        .collect::<Vec<_>>()
        .join("\n")
}

/// Pairs with the server at `address` and keeps it as the environment
/// `name`, telling `say` what the person pairing is to do and how it went.
pub async fn pair(
    places: &Places,
    address: &str,
    name: Option<String>,
    client: &str,
    code: PairingCode,
    mut say: impl FnMut(String),
) -> Result<String, String> {
    let address = with_port(address);
    let name = name.unwrap_or_else(|| name_for(&address));
    if !is_name(&name) || name == LOCAL {
        return Err(format!(
            "{name:?} cannot name an environment; give one of letters, digits, '-', '_' and '.' with --name"
        ));
    }
    let mut kept = Environments::load(&places.environments)?;
    if kept.environments.contains_key(&name) {
        return Err(format!(
            "an environment is named {name:?} already; forget it first, or give another with --name"
        ));
    }
    let identity = places.identity()?;
    let stream = tokio::net::TcpStream::connect(&address)
        .await
        .map_err(|e| format!("cannot reach the server at {address}: {e}"))?;
    let (read, write) = adroit_link::byte_stream(stream);
    say(format!(
        "On the server, run `adroit-server remote pair` and type the code {code}"
    ));
    let paired = adroit_link::pair(read, write, &identity, client, &code, || {
        say("Waiting for the server's operator to type the code…".into())
    })
    .await;
    let server = match paired {
        Ok(server) => server,
        // It may have paired: linking tells.
        Err(PairError::Unconfirmed(server)) => {
            let remote = super::Environment::Remote(Remote {
                address: address.clone(),
                server,
            });
            super::connect(&remote, &identity)
                .await
                .map_err(|e| format!("the pairing was not confirmed: {e}"))?;
            server
        }
        Err(e) => return Err(format!("cannot pair with the server at {address}: {e}")),
    };
    kept.environments
        .insert(name.clone(), Remote { address, server });
    kept.save(&places.environments)?;
    Ok(format!("Paired with {server} as the environment {name}"))
}

/// Forgets the environment `name`; this client's key stays paired with its
/// server until the server revokes it.
pub fn forget(places: &Places, name: &str) -> Result<String, String> {
    let mut kept = Environments::load(&places.environments)?;
    if kept.environments.remove(name).is_none() {
        return Err(format!("no environment is named {name:?}"));
    }
    kept.save(&places.environments)?;
    Ok(format!("Forgot the environment {name}"))
}

/// The name this machine pairs under unless given another.
pub fn this_machine() -> String {
    let host = std::process::Command::new("hostname")
        .output()
        .ok()
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .map(|host| host.trim().to_string())
        .filter(|host| !host.is_empty());
    match host {
        Some(host) => format!("adroit CLI on {host}"),
        None => "adroit CLI".into(),
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;
    use std::time::Duration;

    use adroit_link::{Identity, PeerFile, Server};

    use super::*;

    fn args(words: &[&str]) -> Vec<String> {
        words.iter().map(|w| w.to_string()).collect()
    }

    fn places(dir: &Path) -> Places {
        Places {
            key: dir.join("state/client.key"),
            environments: dir.join("config/environments.toml"),
            local: dir.join("server"),
        }
    }

    #[test]
    fn each_operation_takes_its_own_words_and_no_other() {
        assert_eq!(parse(&args(&["list"])), Some(Asked::List { json: false }));
        assert_eq!(
            parse(&args(&["list", "--json"])),
            Some(Asked::List { json: true })
        );
        assert_eq!(
            parse(&args(&[
                "pair",
                "work:7413",
                "--name",
                "work",
                "--as",
                "laptop"
            ])),
            Some(Asked::Pair {
                address: "work:7413".into(),
                name: Some("work".into()),
                client: Some("laptop".into()),
            })
        );
        assert_eq!(
            parse(&args(&["forget", "work"])),
            Some(Asked::Forget {
                name: "work".into()
            })
        );
        assert_eq!(parse(&args(&["pair"])), None);
        assert_eq!(parse(&args(&["pair", "--name", "work"])), None);
        assert_eq!(
            parse(&args(&["pair", "a", "--name", "x", "--name", "y"])),
            None
        );
        assert_eq!(parse(&args(&["list", "--all"])), None);
        assert_eq!(parse(&args(&["forget"])), None);
        assert_eq!(parse(&args(&["switch", "work"])), None);
    }

    /// A server listening on TCP that pairs whoever asks with the code the
    /// test hands it.
    async fn pairing_server() -> (String, Arc<Server>, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let peers = Arc::new(PeerFile::open(dir.path().join("peers.json")).unwrap());
        let server = Arc::new(Server::new(Identity::generate(), peers));
        server.pairing().open(Duration::from_secs(60));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let serving = server.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let serving = serving.clone();
                tokio::spawn(async move {
                    let (read, write) = adroit_link::byte_stream(stream);
                    let _ = serving
                        .accept(read, write, adroit_link::Origin::Elsewhere)
                        .await;
                });
            }
        });
        (address, server, dir)
    }

    /// Approves the first request to come with `code`, as the operator does.
    fn approve(server: Arc<Server>, code: PairingCode) {
        tokio::spawn(async move {
            loop {
                if let Some(request) = server.pairing().requests().first() {
                    server.pairing().approve(request.id, code).await.unwrap();
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        });
    }

    #[tokio::test]
    async fn a_server_paired_with_is_kept_by_name_and_linked_to_from_then_on() {
        let (address, server, _server_dir) = pairing_server().await;
        let dir = tempfile::tempdir().unwrap();
        let places = places(dir.path());
        let code = PairingCode::generate();
        approve(server.clone(), code.clone());
        let mut said = Vec::new();
        let done = pair(
            &places,
            &address,
            Some("work".into()),
            "test",
            code.clone(),
            |line| said.push(line),
        )
        .await
        .unwrap();
        assert!(said[0].contains(&code.to_string()), "{said:?}");
        let fingerprint = server.identity().fingerprint();
        assert!(done.contains(&fingerprint.to_string()), "{done}");

        let kept = Environments::load(&places.environments).unwrap();
        let remote = kept.environments["work"].clone();
        assert_eq!(
            remote,
            Remote {
                address,
                server: fingerprint
            }
        );
        let identity = places.identity().unwrap();
        super::super::connect(&super::super::Environment::Remote(remote), &identity)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_name_taken_or_reserved_is_refused_before_the_server_is_asked() {
        let dir = tempfile::tempdir().unwrap();
        let places = places(dir.path());
        let mut kept = Environments::default();
        kept.environments.insert(
            "work".into(),
            Remote {
                address: "work:7413".into(),
                server: Identity::generate().fingerprint(),
            },
        );
        kept.save(&places.environments).unwrap();
        // Nothing listens there: a refusal that asked would say so instead.
        let nowhere = "127.0.0.1:1";
        for name in ["work", LOCAL, "a b"] {
            let refused = pair(
                &places,
                nowhere,
                Some(name.into()),
                "test",
                PairingCode::generate(),
                |_| {},
            )
            .await
            .unwrap_err();
            assert!(!refused.contains("cannot reach"), "{refused}");
        }
    }

    #[test]
    fn an_environment_forgotten_is_no_longer_listed() {
        let dir = tempfile::tempdir().unwrap();
        let places = places(dir.path());
        let mut kept = Environments::default();
        let server = Identity::generate().fingerprint();
        kept.environments.insert(
            "work".into(),
            Remote {
                address: "work:7413".into(),
                server,
            },
        );
        kept.save(&places.environments).unwrap();
        let shown = listed(&places, &kept, false);
        assert_eq!(
            shown,
            format!(
                "local\t{}\nwork\twork:7413\t{server}",
                places.local.display()
            )
        );

        forget(&places, "work").unwrap();
        assert!(forget(&places, "work").is_err());
        let kept = Environments::load(&places.environments).unwrap();
        assert_eq!(
            listed(&places, &kept, false),
            format!("local\t{}", places.local.display())
        );
    }
}
