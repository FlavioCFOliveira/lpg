//! A host of the Bolt server endpoint, for tests and measurements only: the
//! driver suite (`.config/bolt-drivers.sh`) and the benchmark framework.
//!
//! ```text
//! cargo run --example bolt_host --features bolt -- DIRECTORY [--user NAME]
//!     [--password TEXT] [--port N] [--noauth-port N] [--memory BYTES]
//! ```
//!
//! It creates a database in the empty `DIRECTORY`, or opens the one there, and
//! listens on 127.0.0.1 on two ports, 0 for free ones: the first accepts the
//! basic credentials given and no others, the second every client. It
//! prints `bolt ADDRESS` and `noauth ADDRESS`, one line each, and serves
//! until the end of its standard input; it then closes the database.
//!
//! The database has a uniqueness constraint on `(:U {k})`, which the driver
//! suite needs and GQL has no statement for.

use std::io::Read;
use std::path::PathBuf;
use std::sync::Arc;

use lpg::auth::{Action, Authenticated, Authoriser, BoxFuture, Object};
use lpg::bolt::Server;
use lpg::storage::FsStorage;
use lpg::{ConstraintKind, Database, Entity, Limits, Options};
use tokio::net::TcpListener;
use tokio::task::JoinSet;

type Failure = Box<dyn std::error::Error>;

/// Lets everybody do everything once authenticated.
struct Host {
    /// The basic credentials, or `None` to accept any client.
    account: Option<String>,
    user: String,
}

impl Authoriser for Host {
    fn authenticate<'a>(
        &'a self,
        scheme: &'a str,
        credentials: &'a str,
    ) -> BoxFuture<'a, Option<Authenticated>> {
        // Not in constant time: this is a host for tests.
        let known = match &self.account {
            None => true,
            Some(account) => scheme == "basic" && credentials == account,
        };
        let who = known.then(|| Authenticated {
            principal: self.user.clone(),
            home_schema: None,
            home_graph: None,
        });
        Box::pin(async move { who })
    }

    fn impersonate<'a>(&'a self, _: &'a str, target: &'a str) -> BoxFuture<'a, Option<String>> {
        // Only itself, as a Neo4j without other users.
        Box::pin(async move { (target == self.user).then(|| target.to_string()) })
    }

    fn authorise<'a>(
        &'a self,
        _: &'a str,
        _: Action,
        _: &'a Object,
        _: &'a str,
    ) -> BoxFuture<'a, bool> {
        Box::pin(async { true })
    }
}

struct Arguments {
    directory: PathBuf,
    user: String,
    password: String,
    port: u16,
    noauth_port: u16,
    memory: u64,
}

fn arguments() -> Result<Arguments, Failure> {
    let mut a = Arguments {
        directory: PathBuf::new(),
        user: "neo4j".to_string(),
        password: "lpg-bolt-drivers".to_string(),
        port: 0,
        noauth_port: 0,
        memory: 1 << 30,
    };
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if !arg.starts_with("--") {
            a.directory = arg.into();
            continue;
        }
        let value = args.next().ok_or_else(|| format!("{arg} needs a value"))?;
        match arg.as_str() {
            "--user" => a.user = value,
            "--password" => a.password = value,
            "--port" => a.port = value.parse()?,
            "--noauth-port" => a.noauth_port = value.parse()?,
            "--memory" => a.memory = value.parse()?,
            _ => return Err(format!("unknown option {arg}").into()),
        }
    }
    if a.directory.as_os_str().is_empty() {
        return Err("the directory of the database is missing".into());
    }
    Ok(a)
}

fn main() -> Result<(), Failure> {
    let a = arguments()?;
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(run(a))
}

async fn run(a: Arguments) -> Result<(), Failure> {
    let host = |account| {
        Arc::new(Host {
            account,
            user: a.user.clone(),
        })
    };
    let options = Options::new(host(None));
    let storage = Arc::new(FsStorage);
    let empty = std::fs::read_dir(&a.directory)?.next().is_none();
    let db = if empty {
        let db = Database::create(&a.directory, storage, a.memory, &a.user, options).await?;
        let session = db.session(&a.user, None, None).await?;
        let unique = ConstraintKind::Unique;
        session
            .create_constraint("/public/lpg", unique, Entity::Node, "U", &["k"])
            .await?;
        db
    } else {
        Database::open(&a.directory, storage, a.memory, options).await?
    };

    let mut connections = JoinSet::new();
    let mut listeners = JoinSet::new();
    let (send, mut accepted) = tokio::sync::mpsc::channel(64);
    for (name, port, account) in [
        ("bolt", a.port, Some(format!("{}:{}", a.user, a.password))),
        ("noauth", a.noauth_port, None),
    ] {
        let listener = TcpListener::bind(("127.0.0.1", port)).await?;
        let address = listener.local_addr()?.to_string();
        println!("{name} {address}");
        let server = Server::new(db.clone(), address, Limits::default(), host(account));
        let send = send.clone();
        listeners.spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let _ = stream.set_nodelay(true);
                if send.send(Some((server.clone(), stream))).await.is_err() {
                    return;
                }
            }
        });
    }
    std::thread::spawn(move || {
        let _ = std::io::stdin().read_to_end(&mut Vec::new());
        let _ = send.blocking_send(None);
    });
    while let Some(Some((server, stream))) = accepted.recv().await {
        connections.spawn(async move { server.serve(stream).await });
        while connections.try_join_next().is_some() {}
    }
    listeners.shutdown().await;
    connections.shutdown().await;
    db.close().await?;
    println!("closed");
    Ok(())
}
