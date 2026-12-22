//! Pairing and accounts end to end: servers in this process, clients
//! through the library.

#![cfg(unix)]

use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cmdterm_remote::book::{Book, Kind};
use cmdterm_remote::keys::Identity;
use cmdterm_remote::server::{Server, ServerConfig};
use cmdterm_remote::{Paths, accounts, client, enroll, projects};

struct Machine {
    paths: Paths,
    server: Arc<Server>,
    address: String,
}

impl Drop for Machine {
    fn drop(&mut self) {
        self.server.stop();
    }
}

/// A machine called `name` that serves on a free port; a desktop when
/// `personal`.
fn machine(root: &std::path::Path, name: &str, personal: bool) -> Machine {
    cmdterm_env::set_proxy_bridge(PathBuf::from("/usr/bin/true"));
    let paths = Paths::new(Some(root.join(name)));
    Book {
        name: name.into(),
        owner: if personal {
            "Anna".into()
        } else {
            String::new()
        },
        ..Book::default()
    }
    .save(&paths.book())
    .unwrap();
    let identity = Identity::load_or_generate(&paths.identity()).unwrap();
    let server = Server::with_config(paths.clone(), identity, ServerConfig::default());
    server.set_personal(personal);
    let address = server.spawn("127.0.0.1:0").unwrap().to_string();
    server.set_advertise(vec![address.clone()]);
    Machine {
        paths,
        server,
        address,
    }
}

fn me(machine: &Machine) -> enroll::PeerInfo {
    enroll::me(&machine.paths, vec![machine.address.clone()])
}

fn list(paths: &Paths, name: &str) -> Vec<projects::SharedProject> {
    let out = client::call(
        paths,
        name,
        projects::PROGRAM,
        &[],
        b"",
        Duration::from_secs(10),
    )
    .unwrap();
    assert_eq!(out.code, 0, "{}", String::from_utf8_lossy(&out.stderr));
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn two_desktops_pair_both_ways_with_one_code() {
    let dir = tempfile::tempdir().unwrap();
    let desk = machine(dir.path(), "desk", true);
    let laptop = machine(dir.path(), "laptop", true);

    // Nothing waits for a code yet, so an unknown key gets nowhere.
    let error = enroll::pair(
        &laptop.paths,
        &desk.address,
        "AB-CDEFG-HJKMN",
        me(&laptop),
        true,
    )
    .unwrap_err();
    assert!(error.to_string().contains("not authorized"), "{error}");

    let code = desk
        .server
        .invite(accounts::OWNER, Some("laptop"))
        .unwrap()
        .code;
    let (name, joined) =
        enroll::pair(&laptop.paths, &desk.address, &code, me(&laptop), true).unwrap();
    assert_eq!(name, "desk");
    assert_eq!(joined.server.kind, Kind::Desktop);
    assert_eq!(joined.account.id, accounts::OWNER);

    // The laptop reaches the desk by name, and the desk the laptop.
    client::connect(&laptop.paths, "desk").unwrap();
    let desk_book = Book::load(&desk.paths.book());
    assert_eq!(desk_book.by_name("laptop").unwrap().kind, Kind::Desktop);
    client::connect(&desk.paths, "laptop").unwrap();

    // The code is spent.
    let again = enroll::pair(&laptop.paths, &desk.address, &code, me(&laptop), true);
    assert!(again.is_err());

    // A project the laptop adds on the desk is listed for both.
    let folder = dir.path().join("src-app");
    std::fs::create_dir(&folder).unwrap();
    let out = client::call(
        &laptop.paths,
        "desk",
        projects::PROGRAM,
        &["add", "app", &folder.to_string_lossy(), "git"],
        b"",
        Duration::from_secs(10),
    )
    .unwrap();
    assert_eq!(out.code, 0, "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(list(&laptop.paths, "desk")[0].root, folder);
}

#[test]
fn a_wrong_code_fails_and_spends_attempts() {
    let dir = tempfile::tempdir().unwrap();
    let desk = machine(dir.path(), "desk", true);
    let laptop = machine(dir.path(), "laptop", true);
    let code = desk.server.invite(accounts::OWNER, None).unwrap().code;
    let wrong = format!("{}ZZZZZZZZZZ", &code[..2]);
    for _ in 0..5 {
        let error =
            enroll::pair(&laptop.paths, &desk.address, &wrong, me(&laptop), true).unwrap_err();
        assert_eq!(
            error.kind(),
            std::io::ErrorKind::PermissionDenied,
            "{error}"
        );
    }
    // Five wrong guesses used the code up, so the right one fails too.
    assert!(enroll::pair(&laptop.paths, &desk.address, &code, me(&laptop), true).is_err());
    assert!(Book::load(&laptop.paths.book()).by_name("desk").is_none());
}

#[test]
fn devices_of_one_account_on_a_server_share_its_projects() {
    let dir = tempfile::tempdir().unwrap();
    let server = machine(dir.path(), "shared", false);
    let first = machine(dir.path(), "first", true);
    let second = machine(dir.path(), "second", true);
    let other = machine(dir.path(), "other", true);

    let mut people = accounts::Accounts::default();
    people.ensure("anna", "Anna");
    people.ensure("ben", "Ben");
    people.save(&server.paths.accounts()).unwrap();

    let code = server.server.invite("anna", None).unwrap().code;
    let (name, joined) =
        enroll::pair(&first.paths, &server.address, &code, me(&first), false).unwrap();
    assert_eq!(name, "shared");
    assert_eq!(joined.server.kind, Kind::Server);
    assert_eq!(joined.account.name, "Anna");
    // A server is not the person's: it may not connect back.
    assert!(client::connect(&server.paths, "first").is_err());

    // The first device makes a code for the second.
    let invite = enroll::remote_invite(&first.paths, "shared").unwrap();
    enroll::pair(
        &second.paths,
        &server.address,
        &invite.code,
        me(&second),
        false,
    )
    .unwrap();
    let ben = server.server.invite("ben", None).unwrap().code;
    enroll::pair(&other.paths, &server.address, &ben, me(&other), false).unwrap();

    let folder = dir.path().join("work");
    std::fs::create_dir(&folder).unwrap();
    let out = client::call(
        &first.paths,
        "shared",
        projects::PROGRAM,
        &["add", "work", &folder.to_string_lossy(), "git"],
        b"",
        Duration::from_secs(10),
    )
    .unwrap();
    assert_eq!(out.code, 0, "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(list(&second.paths, "shared").len(), 1);
    assert!(
        list(&other.paths, "shared").is_empty(),
        "another person sees none of it"
    );

    // Its settings are the account's too.
    let config = r#"{"base":"develop","writable":["/srv/data"]}"#;
    let configure = |config: &str| {
        let args = ["configure", &folder.to_string_lossy(), config];
        let timeout = Duration::from_secs(10);
        client::call(
            &first.paths,
            "shared",
            projects::PROGRAM,
            &args,
            b"",
            timeout,
        )
        .is_ok_and(|out| out.code == 0)
    };
    assert!(configure(config));
    let seen = list(&second.paths, "shared")[0].config.clone().unwrap();
    assert_eq!(seen.base.as_deref(), Some("develop"));
    assert_eq!(seen.writable, ["/srv/data"]);
    assert!(!configure(r#"{"base":"--output=x"}"#));

    let info = enroll::account_info(&second.paths, "shared").unwrap();
    assert_eq!(info.devices.len(), 2);
    assert!(info.devices.iter().any(|d| d.this && d.name == "second"));
}

#[test]
fn a_machine_that_calls_itself_a_desktop_gets_no_access_unless_it_is_the_users() {
    let dir = tempfile::tempdir().unwrap();
    // Claims to be a desktop, as a hostile server could.
    let liar = machine(dir.path(), "liar", true);
    let laptop = machine(dir.path(), "laptop", true);
    let code = liar.server.invite(accounts::OWNER, None).unwrap().code;
    enroll::pair(&laptop.paths, &liar.address, &code, me(&laptop), false).unwrap();
    let book = Book::load(&laptop.paths.book());
    assert_eq!(book.by_name("liar").unwrap().kind, Kind::Server);
    client::connect(&laptop.paths, "liar").unwrap();
    assert!(client::connect(&liar.paths, "laptop").is_err());
}

#[test]
fn a_removed_desktop_is_locked_out_everywhere_and_stays_gone() {
    let dir = tempfile::tempdir().unwrap();
    let desk = machine(dir.path(), "desk", true);
    let laptop = machine(dir.path(), "laptop", true);
    let tablet = machine(dir.path(), "tablet", true);
    let code = desk.server.invite(accounts::OWNER, None).unwrap().code;
    enroll::pair(&laptop.paths, &desk.address, &code, me(&laptop), true).unwrap();
    let code = desk.server.invite(accounts::OWNER, None).unwrap().code;
    enroll::pair(&tablet.paths, &desk.address, &code, me(&tablet), true).unwrap();

    // The laptop learns of the tablet from the desk, and lets it in.
    assert!(enroll::sync_machines(&laptop.paths, "desk").unwrap());
    client::connect(&laptop.paths, "tablet").unwrap();
    client::connect(&tablet.paths, "laptop").unwrap();
    assert!(!enroll::sync_machines(&laptop.paths, "desk").unwrap());

    // Removed on the laptop only, syncing with the desk does not bring it
    // back, and the desk drops it once it compares its book.
    enroll::forget_machine(&laptop.paths, "tablet")
        .unwrap()
        .unwrap();
    assert!(client::connect(&tablet.paths, "laptop").is_err());
    assert!(!enroll::sync_machines(&laptop.paths, "desk").unwrap());
    assert!(Book::load(&laptop.paths.book()).by_name("tablet").is_none());
    assert!(enroll::sync_machines(&desk.paths, "laptop").unwrap());
    assert!(client::connect(&tablet.paths, "desk").is_err());
}

#[test]
fn a_guest_may_pair_and_nothing_else() {
    let dir = tempfile::tempdir().unwrap();
    let server = machine(dir.path(), "shared", false);
    let stranger = machine(dir.path(), "stranger", true);
    let mut people = accounts::Accounts::default();
    people.ensure("anna", "Anna");
    people.save(&server.paths.accounts()).unwrap();
    server.server.invite("anna", None).unwrap();
    let (mut session, _) = client::connect_untrusted(&stranger.paths, &server.address).unwrap();
    assert!(session.options.guest);
    for (id, program) in [(1, "id"), (2, projects::PROGRAM), (3, enroll::ACCOUNT)] {
        let result = client::exchange(&mut session, id, program, &[], b"", |_| {});
        assert!(result.is_err(), "{program}");
    }
}

/// An OpenID Connect provider on 127.0.0.1 where the person in the returned
/// slot approves every login at once: their subject, which is their email's
/// name at example.org too.
fn provider() -> (cmdterm_remote::oidc::Provider, Arc<Mutex<String>>) {
    use base64::Engine as _;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let person = Arc::new(Mutex::new(String::new()));
    let (issuer, who) = (base.clone(), person.clone());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut request = String::new();
            reader.read_line(&mut request).unwrap();
            let mut length = 0;
            loop {
                let mut header = String::new();
                reader.read_line(&mut header).unwrap();
                if header.trim().is_empty() {
                    break;
                }
                if let Some((name, value)) = header.split_once(':')
                    && name.eq_ignore_ascii_case("content-length")
                {
                    length = value.trim().parse().unwrap();
                }
            }
            reader.read_exact(&mut vec![0; length]).unwrap();
            let answer = match request.split(' ').nth(1).unwrap_or_default() {
                "/.well-known/openid-configuration" => serde_json::json!({
                    "issuer": issuer,
                    "device_authorization_endpoint": format!("{issuer}/device"),
                    "token_endpoint": format!("{issuer}/token"),
                }),
                "/device" => serde_json::json!({
                    "device_code": "dev", "user_code": "ABCD-EFGH", "interval": 1,
                    "verification_uri": format!("{issuer}/activate"), "expires_in": 60,
                }),
                _ => {
                    let person = who.lock().unwrap().clone();
                    let expires = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap()
                        .as_secs()
                        + 300;
                    let claims = serde_json::json!({
                        "iss": issuer, "aud": "remote", "exp": expires, "sub": person,
                        "email": format!("{person}@example.org"), "email_verified": true,
                        "name": person,
                    });
                    let part = |text: String| URL_SAFE_NO_PAD.encode(text);
                    serde_json::json!({
                        "access_token": "at", "token_type": "Bearer",
                        "id_token": format!(
                            "{}.{}.sig",
                            part(r#"{"alg":"RS256"}"#.into()),
                            part(claims.to_string())
                        ),
                    })
                }
            }
            .to_string();
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
                 Content-Length: {}\r\nConnection: close\r\n\r\n{answer}",
                answer.len()
            );
        }
    });
    let provider = cmdterm_remote::oidc::Provider {
        issuer: base,
        client_id: "remote".into(),
        client_secret: None,
        scopes: "email profile".into(),
    };
    (provider, person)
}

#[test]
fn single_sign_on_gives_the_same_person_the_same_projects_on_every_device() {
    let dir = tempfile::tempdir().unwrap();
    cmdterm_env::set_proxy_bridge(PathBuf::from("/usr/bin/true"));
    let (oidc, person) = provider();
    let paths = Paths::new(Some(dir.path().join("shared")));
    let identity = Identity::load_or_generate(&paths.identity()).unwrap();
    let mut config = ServerConfig::default();
    config.login.oidc = Some(oidc);
    config.login.signup = true;
    config.login.allowed_domains = vec!["example.org".into()];
    let server = Server::with_config(paths.clone(), identity, config);
    let address = server.spawn("127.0.0.1:0").unwrap().to_string();

    let first = machine(dir.path(), "first", true);
    let second = machine(dir.path(), "second", true);
    let other = machine(dir.path(), "other", true);
    let log_in = |device: &Machine, who: &str| {
        *person.lock().unwrap() = who.into();
        let known = device.paths.known_hosts();
        cmdterm_remote::keys::trust_host(&known, &address, server.public_key()).unwrap();
        let mut code = String::new();
        let (name, _) = enroll::login(&device.paths, &address, me(device), |prompt| {
            code = prompt.user_code.clone();
        })
        .unwrap();
        assert_eq!(code, "ABCD-EFGH");
        name
    };
    let on_first = log_in(&first, "anna");
    let on_second = log_in(&second, "anna");
    let on_other = log_in(&other, "ben");

    let folder = dir.path().join("work");
    std::fs::create_dir(&folder).unwrap();
    let out = client::call(
        &first.paths,
        &on_first,
        projects::PROGRAM,
        &["add", "work", &folder.to_string_lossy(), "git"],
        b"",
        Duration::from_secs(10),
    )
    .unwrap();
    assert_eq!(out.code, 0, "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(list(&second.paths, &on_second)[0].root, folder);
    assert!(list(&other.paths, &on_other).is_empty());
    assert_eq!(
        accounts::Accounts::load(&paths.accounts())
            .unwrap()
            .accounts
            .len(),
        2
    );
    server.stop();
}
