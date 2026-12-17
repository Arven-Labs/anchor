//! Testes da identidade e do estado por destino (ADR 0013, fatia i).

use std::fs;
use std::path::PathBuf;

use super::destination::{
    remote_destination_id, state_path_for, Destination, DestinationError, DestinationId, RemoteId,
};
use super::key::has_state;
use super::state_path_in;
use super::STATE_DIR;

fn data_dir(name: &str) -> PathBuf {
    let mut rng = rand::rngs::OsRng;
    let dir = std::env::temp_dir().join(format!(
        "anchor_destination_test_{}_{:08x}",
        name,
        rand::RngCore::next_u32(&mut rng)
    ));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

#[test]
fn a_remote_destination_id_is_the_sha256_of_canonical_url_and_account() {
    // Vetor calculado fora do Rust com `hashlib.sha256` (Python) sobre
    // "https://hub.example.com\0" + conta (sem barra final).
    let id = remote_destination_id("https://hub.example.com", "0192f0c4-8a00-7000-8000-000000000001")
        .expect("valid destination");
    assert_eq!(id.as_str(), "4af3a58187b191053fd9f71b1581e15b80ef9a0ef7861c70500045c3159127bb");
}

#[test]
fn the_remote_destination_id_canonicalizes_the_url_and_refuses_unsafe_input() {
    // Equivalentes canônicos da mesma base: host maiúsculo, porta padrão e barra final.
    let base = remote_destination_id("https://hub.example.com", "account-a").expect("valid");
    let variants = [
        "https://Hub.Example.com",
        "https://hub.example.com:443",
        "https://hub.example.com/",
        "https://HUB.EXAMPLE.COM:443/",
    ];
    let mut wrong = Vec::new();
    for url in variants {
        match remote_destination_id(url, "account-a") {
            Ok(id) if id == base => {}
            other => wrong.push(format!("{url}: expected the canonical id, got {other:?}")),
        }
    }
    // Loopback aceita http (como o HubStore); canonicaliza a porta e a barra final. `localhost`
    // exato, IPv4 e IPv6 entre colchetes; um nome que só começa como loopback é recusado abaixo.
    let local = remote_destination_id("http://127.0.0.1:8080/", "account-a").expect("loopback http");
    let local_bare = remote_destination_id("http://127.0.0.1:8080", "account-a").expect("loopback http");
    if local != local_bare {
        wrong.push(format!("loopback http did not canonicalize: {local:?} / {local_bare:?}"));
    }
    for url in ["http://localhost/", "http://localhost", "http://[::1]:8080/", "http://[::1]:8080"] {
        if let Err(error) = remote_destination_id(url, "account-a") {
            wrong.push(format!("{url}: loopback http was refused: {error:?}"));
        }
    }
    let bad_urls = [
        ("ftp scheme", "ftp://hub.example.com"),
        ("plain http off loopback", "http://hub.example.com"),
        ("localhost lookalike", "http://localhost.evil.com"),
        ("loopback lookalike", "http://127.0.0.1.evil.com"),
        ("credentials", "https://user:password@hub.example.com"),
        ("path", "https://hub.example.com/arca/v1"),
        ("query", "https://hub.example.com/?x=1"),
        ("fragment", "https://hub.example.com/#x"),
        ("not a url", "not a url"),
        ("empty", ""),
    ];
    let refused: Vec<&str> = bad_urls
        .iter()
        .filter(|(_, url)| remote_destination_id(url, "account-a").is_ok())
        .map(|(name, _)| *name)
        .collect();
    if !refused.is_empty() {
        wrong.push(format!("accepted invalid urls: {refused:?}"));
    }
    let bad_accounts = [
        ("empty", ""),
        ("space", "account a"),
        ("nul", "account\0a"),
        ("newline", "account\na"),
    ];
    let refused_accounts: Vec<&str> = bad_accounts
        .iter()
        .filter(|(_, account)| remote_destination_id("https://hub.example.com", account).is_ok())
        .map(|(name, _)| *name)
        .collect();
    if !refused_accounts.is_empty() {
        wrong.push(format!("accepted invalid accounts: {refused_accounts:?}"));
    }
    if remote_destination_id("http://hub.example.com", "account-a") != Err(DestinationError::InsecureUrl) {
        wrong.push("plain http off loopback must be InsecureUrl".to_string());
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn the_destination_id_separates_url_from_account_and_uses_lowercase_hex() {
    let same_url_other_account =
        remote_destination_id("https://hub.example.com", "0192f0c4-8a00-7000-8000-000000000002")
            .expect("valid destination");
    let other_url_same_account =
        remote_destination_id("https://other.example.com", "0192f0c4-8a00-7000-8000-000000000001")
            .expect("valid destination");
    let base = remote_destination_id("https://hub.example.com", "0192f0c4-8a00-7000-8000-000000000001")
        .expect("valid destination");
    let wrong: Vec<&str> = [
        ("same account, other url", other_url_same_account.as_str()),
        ("same url, other account", same_url_other_account.as_str()),
    ]
    .into_iter()
    .filter(|(_, id)| *id == base.as_str())
    .map(|(name, _)| name)
    .collect();
    assert!(wrong.is_empty(), "ids repeated: {wrong:?}");
    let ids = [
        base.as_str().to_string(),
        same_url_other_account.as_str().to_string(),
        other_url_same_account.as_str().to_string(),
    ];
    let bad: Vec<String> = ids
        .iter()
        .filter(|id| id.len() != 64 || !id.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')))
        .cloned()
        .collect();
    assert!(bad.is_empty(), "not 64 lowercase hex: {bad:?}");
}

#[test]
fn a_remote_id_refuses_traversal_wrong_length_and_uppercase() {
    let bad_inputs: Vec<(&str, String)> = vec![
        ("traversal", "../state".to_string()),
        ("bar", format!("{}/{}", "a".repeat(31), "b".repeat(32))),
        ("short", "a".repeat(63)),
        ("long", "a".repeat(65)),
        ("uppercase", "A".repeat(64)),
        ("non-hex", "g".repeat(64)),
        ("empty", String::new()),
    ];
    let accepted: Vec<&str> = bad_inputs
        .iter()
        .filter(|(_, raw)| RemoteId::parse(raw).is_ok())
        .map(|(name, _)| *name)
        .collect();
    assert!(accepted.is_empty(), "accepted invalid ids: {accepted:?}");
    // Controle positivo: o id válido passa.
    assert!(RemoteId::parse(&"ab".repeat(32)).is_ok());
    // O `Deserialize` do marcador usa a mesma regra.
    let refused = [
        format!("\"{}\"", "A".repeat(64)),
        format!("\"{}\"", "a".repeat(63)),
        "\"../state\"".to_string(),
    ];
    let accepted_by_serde: Vec<&String> =
        refused.iter().filter(|raw| serde_json::from_str::<RemoteId>(raw).is_ok()).collect();
    assert!(accepted_by_serde.is_empty(), "serde accepted invalid ids: {accepted_by_serde:?}");
    let ok = serde_json::from_str::<RemoteId>(&format!("\"{}\"", "ab".repeat(32))).expect("valid id");
    assert_eq!(ok.as_str(), "ab".repeat(32));
}

#[test]
fn each_destination_has_its_own_state_file_and_local_keeps_the_old_one() {
    let data = data_dir("paths");
    let id = remote_destination_id("https://hub.example.com", "0192f0c4-8a00-7000-8000-000000000001")
        .expect("valid destination");
    let local = Destination::Local { store_dir: data.join("store") };
    assert_eq!(local.id(), DestinationId::Local);
    assert_eq!(state_path_for(&data, &local.id()), state_path_in(&data));
    assert_eq!(
        state_path_for(&data, &DestinationId::Remote(id.clone())),
        data.join(STATE_DIR).join(format!("remote-{}.json", id.as_str()))
    );
    let remote = Destination::Remote { id };
    assert_eq!(
        remote.id(),
        DestinationId::Remote(
            remote_destination_id("https://hub.example.com", "0192f0c4-8a00-7000-8000-000000000001")
                .expect("valid destination")
        )
    );
    assert_eq!(local.local_store_dir(), Some(data.join("store").as_path()));
    assert_eq!(remote.local_store_dir(), None);
    let _ = fs::remove_dir_all(&data);
}

/// Caracterização: `has_state` já olhava a pasta inteira, então um estado remoto nela conta como
/// "esta instalação já tem estado" mesmo sem `state.json`. Trava a regra de "qualquer destino"
/// (ADR 0013 §6) contra uma futura troca para checar só o arquivo local.
#[test]
fn a_state_file_of_a_remote_destination_also_counts_as_this_installation_having_state() {
    let data = data_dir("has_state");
    let state_dir = data.join(STATE_DIR);
    fs::create_dir_all(&state_dir).expect("create state dir");
    let id = remote_destination_id("https://hub.example.com", "0192f0c4-8a00-7000-8000-000000000001")
        .expect("valid destination");
    fs::write(state_dir.join(format!("remote-{}.json", id.as_str())), b"{}").expect("write remote state");
    assert_eq!(has_state(&data), Ok(true));
    assert!(!state_path_in(&data).exists(), "premise: no local state.json");
    let _ = fs::remove_dir_all(&data);
}
