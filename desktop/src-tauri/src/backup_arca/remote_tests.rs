//! Testes da fronteira com o `HubStore` (ADR 0013 §5 e §8, fatia ii-a parte 1b), sem rede: os
//! erros do armazenamento são montados à mão e o provedor de token é um falso. A ligação de
//! `open_hub` com o provedor limitado é provada por `has` num `HubStore` apontado para
//! `127.0.0.1:1`: o token é conferido antes da rede (`hub.rs:252-254` no rev `969f86a2`). Limites
//! que estes testes NÃO provam: o `HubStore` real contra um gateway (status HTTP, `Retry-After`,
//! TLS), quantas vezes o provedor é chamado (o `HubStore` o chama de novo a cada `401`, até uma
//! vez por página de listagem: o prazo é por chamada, não por operação) e o comportamento contra
//! o gateway/portal reais (`RemoteAccount::hub` já chama `open_hub`/`token_provider` pelos comandos
//! remotos da chave, `commands/backup_key_remote.rs`, mas nenhum teste daqui passa por essa
//! fiação). Os erros mapeados só provam o MAPEAMENTO: um `200` com lista vazia de um gateway hostil
//! continua sendo "vazio" (limite do arca, ADR 0013 §6).
//!
//! A tradução `remote_store_error`/`remote_engine_error` é ligada por `engine_error_for`
//! (`backup_arca/mod.rs`) em `backup`/`list_backups`/`restore` quando o destino é remoto; o
//! `engine_error_for` escolhe o mapeador pelo destino (local segue `BackupError::Store`). Os
//! testes remotos de `generic_tests.rs` (`remote("account-a")`) usam a tradução; os testes de
//! `data_remote_tests.rs` exercitam a composição com `FakeStore`. O `heads()` do arca põe em
//! `rejected` o `InvalidData` e o `Corrupt` de um manifest: esses erros nunca chegam à tabela (no
//! remoto viram `BackupsUnreadable` ou `StoreHasOtherBackups`).

use std::future::{pending, ready};
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use arca_core::engine::EngineError;
use arca_core::object::{ObjectId, ObjectKind};
use arca_core::store::{BlobStore, StoreError};

use super::destination::{remote_destination_id, Destination};
use super::remote::{
    bounded_provider, open_hub, remote_engine_error, remote_store_error, MAX_PROVIDER_DEADLINE, MAX_TOKEN_BYTES,
};
use super::{engine_error_for, heads_error, store_error, BackupError};

const SHORT: Duration = Duration::from_millis(50);
const GUARD: Duration = Duration::from_secs(5);

fn unavailable(kind: io::ErrorKind) -> StoreError {
    StoreError::Unavailable(kind)
}

fn mapped(error: &StoreError) -> BackupError {
    remote_store_error(error)
}

/// Os erros que o `HubStore` do rev `969f86a2` produz e o que o ADR 0013 §8 manda para cada um,
/// mais `AccountGone`, que ele não produz (o `410` chega como `PermissionDenied`).
fn expected_table() -> Vec<(StoreError, BackupError)> {
    vec![
        (StoreError::QuotaExceeded, BackupError::StoreQuotaExceeded),
        (StoreError::AccountGone, BackupError::StoreAccessDenied),
        (unavailable(io::ErrorKind::PermissionDenied), BackupError::StoreAccessDenied),
        (unavailable(io::ErrorKind::ConnectionAborted), BackupError::StoreSecureConnectionRefused),
        (unavailable(io::ErrorKind::TimedOut), BackupError::StoreServiceUnavailable),
        // o `429` que sobra depois da repetição do `HubStore`
        (unavailable(io::ErrorKind::WouldBlock), BackupError::StoreServiceUnavailable),
        (unavailable(io::ErrorKind::ConnectionRefused), BackupError::StoreServiceUnavailable),
        (unavailable(io::ErrorKind::BrokenPipe), BackupError::StoreServiceUnavailable),
        (unavailable(io::ErrorKind::NotFound), BackupError::StoreServiceUnavailable),
        (unavailable(io::ErrorKind::OutOfMemory), BackupError::StoreServiceUnavailable),
        (unavailable(io::ErrorKind::Other), BackupError::StoreServiceUnavailable),
        (unavailable(io::ErrorKind::InvalidInput), BackupError::StoreObjectTooLarge),
        (unavailable(io::ErrorKind::InvalidData), BackupError::StoreExchangeInvalid),
        // `Unsupported` só vem do `delete` do hub, que nada no anchor chama: não é "serviço fora".
        (unavailable(io::ErrorKind::Unsupported), BackupError::Store),
        (StoreError::Corrupt, BackupError::BackupDamaged),
        (StoreError::IdMismatch, BackupError::Store),
    ]
}

#[test]
fn each_remote_store_error_has_its_own_code() {
    let wrong: Vec<String> = expected_table()
        .into_iter()
        .filter(|(error, expected)| mapped(error) != *expected)
        .map(|(error, expected)| format!("{error:?}: expected {expected:?}, got {:?}", mapped(&error)))
        .collect();
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn quota_full_is_not_the_generic_store_error() {
    assert_eq!(mapped(&StoreError::QuotaExceeded), BackupError::StoreQuotaExceeded);
    assert_ne!(mapped(&StoreError::QuotaExceeded), BackupError::Store);
}

#[test]
fn access_denied_does_not_say_whether_it_was_a_401_or_a_403() {
    // O `HubStore` junta 401, 403 e 410 em `PermissionDenied`: há um só código, e não é "sessão".
    assert_eq!(mapped(&unavailable(io::ErrorKind::PermissionDenied)), BackupError::StoreAccessDenied);
    assert_eq!(BackupError::StoreAccessDenied.code(), "BACKUP_STORE_ACCESS_DENIED");
}

#[test]
fn too_large_and_invalid_exchange_are_different_codes() {
    let too_large = mapped(&unavailable(io::ErrorKind::InvalidInput));
    let refused = mapped(&unavailable(io::ErrorKind::InvalidData));
    assert_eq!(too_large, BackupError::StoreObjectTooLarge);
    assert_eq!(refused, BackupError::StoreExchangeInvalid);
    assert_ne!(too_large.code(), refused.code());
}

#[test]
fn the_mapping_never_turns_a_storage_error_into_an_empty_or_missing_backup() {
    let mut wrong = Vec::new();
    for (error, _) in expected_table() {
        for result in [mapped(&error), remote_engine_error(EngineError::Store(error.clone()), heads_error)] {
            if matches!(result, BackupError::NoBackup | BackupError::BackupsUnreadable | BackupError::SeveralTips) {
                wrong.push(format!("{error:?} -> {result:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn an_engine_store_error_takes_the_remote_code_and_the_rest_uses_the_fallback() {
    let timed_out = EngineError::Store(unavailable(io::ErrorKind::TimedOut));
    assert_eq!(remote_engine_error(timed_out, store_error), BackupError::StoreServiceUnavailable);
    let corrupt = EngineError::Store(StoreError::Corrupt);
    assert_eq!(remote_engine_error(corrupt, store_error), BackupError::BackupDamaged);
    // Não é erro do destino: o mapeador local decide (hoje, `Rollback` é "a loja não bate").
    assert_eq!(remote_engine_error(EngineError::Rollback, store_error), BackupError::StoreStateMismatch);
    // E o mapeador que o chamador passa é o que vale para o que não é `Store`.
    assert_eq!(remote_engine_error(EngineError::Rollback, |_| BackupError::Busy), BackupError::Busy);
}

#[test]
fn only_the_remote_destination_gets_the_remote_mapping() {
    let remote = Destination::Remote {
        id: remote_destination_id("https://hub.example.com", "account-a").expect("valid remote destination"),
    };
    let local = Destination::Local { store_dir: PathBuf::from("/tmp/local-backup") };
    let mut wrong = Vec::new();
    for (name, error, expected_remote) in [
        (
            "quota",
            EngineError::Store(StoreError::QuotaExceeded),
            BackupError::StoreQuotaExceeded,
        ),
        (
            "access denied",
            EngineError::Store(unavailable(io::ErrorKind::PermissionDenied)),
            BackupError::StoreAccessDenied,
        ),
        (
            "timed out",
            EngineError::Store(unavailable(io::ErrorKind::TimedOut)),
            BackupError::StoreServiceUnavailable,
        ),
        (
            "tls refused",
            EngineError::Store(unavailable(io::ErrorKind::ConnectionAborted)),
            BackupError::StoreSecureConnectionRefused,
        ),
    ] {
        let got_remote = engine_error_for(&remote, error.clone(), store_error);
        let got_local = engine_error_for(&local, error, store_error);
        if got_remote != expected_remote || got_local != BackupError::Store {
            wrong.push(format!("{name}: remote {got_remote:?}, local {got_local:?}"));
        }
    }
    let remote_rollback = engine_error_for(&remote, EngineError::Rollback, store_error);
    let local_rollback = engine_error_for(&local, EngineError::Rollback, store_error);
    if remote_rollback != BackupError::StoreStateMismatch || local_rollback != BackupError::StoreStateMismatch {
        wrong.push(format!("rollback: remote {remote_rollback:?}, local {local_rollback:?}"));
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[tokio::test]
async fn open_hub_accepts_https_and_refuses_what_the_adr_refuses() {
    let provider = || ready(Ok::<String, StoreError>("token".to_owned()));
    assert!(open_hub("https://gw.example", provider, GUARD).is_ok(), "premise: a valid https base opens");
    let refused = [
        "http://gw.example",
        "https://user:pass@gw.example",
        "https://gw.example/x",
        "https://gw.example/?a=1",
        "https://gw.example/#f",
        "ftp://gw.example",
        "gw.example",
        "",
    ];
    let wrong: Vec<String> = refused
        .iter()
        .filter(|url| open_hub(url, provider, GUARD).err() != Some(BackupError::RemoteConfigInvalid))
        .map(|url| format!("{url:?} was not refused with RemoteConfigInvalid"))
        .collect();
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[tokio::test]
async fn open_hub_keeps_the_hub_rule_for_loopback_http() {
    // Herdado do `HubStore` e do ADR 0013 §8 ("http recusado fora de loopback"): o teste fixa a
    // regra de hoje; mudar para "sempre recusa" é decisão do dono.
    let provider = || ready(Ok::<String, StoreError>("token".to_owned()));
    assert!(open_hub("http://127.0.0.1:1", provider, GUARD).is_ok());
}

#[tokio::test]
async fn open_hub_refuses_a_deadline_that_would_switch_the_timeout_off_or_fail_every_call() {
    let provider = || ready(Ok::<String, StoreError>("token".to_owned()));
    let just_above = MAX_PROVIDER_DEADLINE + Duration::from_nanos(1);
    assert!(open_hub("https://gw.example", provider, MAX_PROVIDER_DEADLINE).is_ok(), "premise: the cap itself opens");
    let wrong: Vec<String> = [Duration::ZERO, just_above, Duration::MAX]
        .into_iter()
        .filter(|deadline| open_hub("https://gw.example", provider, *deadline).err() != Some(BackupError::RemoteConfigInvalid))
        .map(|deadline| format!("{deadline:?} was not refused"))
        .collect();
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[tokio::test]
async fn the_hub_gets_the_bounded_provider_not_the_raw_one() {
    // 4097 'a' passam na checagem de caracteres do `HubStore`: sem o teto do `bounded_provider` o
    // pedido sairia para a rede (recusada em 127.0.0.1:1) e o erro seria outro.
    let big = "a".repeat(MAX_TOKEN_BYTES + 1);
    let store = open_hub("http://127.0.0.1:1", move || ready(Ok::<String, StoreError>(big.clone())), GUARD)
        .expect("premise: a loopback base opens");
    let probe = ObjectId::of(ObjectKind::Blob, b"x");
    let result = tokio::time::timeout(GUARD, store.has(&probe)).await.expect("the call did not return");
    assert_eq!(result, Err(unavailable(io::ErrorKind::PermissionDenied)));
}

#[tokio::test]
async fn the_hub_gives_up_on_a_provider_that_never_answers() {
    let store = open_hub("http://127.0.0.1:1", pending_provider, SHORT).expect("premise: a loopback base opens");
    let probe = ObjectId::of(ObjectKind::Blob, b"x");
    let result = tokio::time::timeout(GUARD, store.has(&probe)).await.expect("the provider deadline did not fire");
    assert_eq!(result, Err(unavailable(io::ErrorKind::TimedOut)));
}

#[tokio::test]
async fn a_refused_configuration_does_not_echo_the_url_or_the_password() {
    let provider = || ready(Ok::<String, StoreError>("token".to_owned()));
    let error = open_hub("https://user:SECRETPASS@gw.example/path", provider, GUARD).err().expect("refused");
    let text = format!("{error:?} {error} {}", error.code());
    assert!(!text.contains("SECRETPASS") && !text.contains("gw.example") && !text.contains("path"), "{text}");
}

#[tokio::test]
async fn the_provider_passes_a_token_of_exactly_the_cap_and_refuses_one_byte_more() {
    let ok = "a".repeat(MAX_TOKEN_BYTES);
    let big = "a".repeat(MAX_TOKEN_BYTES + 1);
    let at_cap = bounded_provider(move || ready(Ok::<String, StoreError>(ok.clone())), GUARD);
    let above = bounded_provider(move || ready(Ok::<String, StoreError>(big.clone())), GUARD);
    assert_eq!(MAX_TOKEN_BYTES, 4096, "copied from the gateway (token.rs:22 at 969f86a2)");
    assert_eq!(at_cap().await, Ok("a".repeat(MAX_TOKEN_BYTES)));
    assert_eq!(above().await, Err(unavailable(io::ErrorKind::PermissionDenied)));
}

#[tokio::test]
async fn a_token_the_hub_would_not_accept_is_refused_before_it_reaches_the_hub() {
    // O `HubStore` transforma um token vazio ou com byte fora de 0x21..=0x7e em
    // `Unavailable(InvalidData)`, e o `heads()` do arca põe esse erro de um manifest em
    // `rejected` ("ilegível"). Recusado aqui vira `PermissionDenied`, que aborta.
    let refused = Err(unavailable(io::ErrorKind::PermissionDenied));
    let cases: [(&str, bool); 8] = [
        ("", false),
        ("a b", false),
        ("tok\n", false),
        ("t\u{e9}ken", false),
        ("\u{7f}", false),
        ("!", true),
        ("~", true),
        ("a.b-c_d~1", true),
    ];
    let mut wrong = Vec::new();
    for (token, accepted) in cases {
        let owned = token.to_owned();
        let provider = bounded_provider(move || ready(Ok::<String, StoreError>(owned.clone())), GUARD);
        let result = provider().await;
        let expected = if accepted { Ok(token.to_owned()) } else { refused.clone() };
        if result != expected {
            wrong.push(format!("{token:?}: expected {expected:?}, got {result:?}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[tokio::test]
async fn the_copied_token_rule_matches_what_the_hub_itself_accepts() {
    // Une a cópia (`is_header_token`) ao original: um `HubStore` CRU, apontado para uma porta
    // fechada de loopback, recusa um token fora da regra com `Unavailable(InvalidData)` ANTES da
    // rede, e aceita um dentro dela (o erro vira a conexão recusada, qualquer outro que não
    // `InvalidData`). Um bump do rev do arca que mude `valid_token` derruba este teste.
    let probe = ObjectId::of(ObjectKind::Blob, b"x");
    let mut wrong = Vec::new();
    for (token, accepted) in [("", false), ("a b", false), ("tok\n", false), ("t\u{e9}ken", false), ("!", true), ("~", true)] {
        let owned = token.to_owned();
        let store = arca_core::hub::HubStore::with_token_provider("http://127.0.0.1:1", move || {
            ready(Ok::<String, StoreError>(owned.clone()))
        })
        .expect("premise: a loopback base opens");
        let result = tokio::time::timeout(GUARD, store.has(&probe)).await.expect("the call did not return");
        let hub_refused = result == Err(unavailable(io::ErrorKind::InvalidData));
        if hub_refused == accepted {
            wrong.push(format!("{token:?}: the hub {} it, the copied rule says {}", if hub_refused { "refused" } else { "accepted" }, if accepted { "accepted" } else { "refused" }));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[tokio::test]
async fn the_provider_uses_the_deadline_it_was_given() {
    // Um provedor que responde em 200 ms: com prazo de 100 ms estoura, com 400 ms responde. Um
    // prazo fixo, ou um múltiplo do pedido, erra um dos dois.
    let slow = || async {
        tokio::time::sleep(Duration::from_millis(200)).await;
        Ok::<String, StoreError>("token".to_owned())
    };
    let short = bounded_provider(slow, Duration::from_millis(100));
    let long = bounded_provider(slow, Duration::from_millis(400));
    assert_eq!(short().await, Err(unavailable(io::ErrorKind::TimedOut)));
    assert_eq!(long().await, Ok("token".to_owned()));
}

#[tokio::test]
async fn an_oversized_token_never_shows_up_in_the_error() {
    let big = "SECRETTOKEN".repeat(1000);
    let provider = bounded_provider(move || ready(Ok::<String, StoreError>(big.clone())), GUARD);
    let error = provider().await.expect_err("too big");
    let mapped = mapped(&error);
    let text = format!("{error:?} {error} {mapped:?} {mapped} {}", mapped.code());
    assert!(!text.contains("SECRETTOKEN"), "{text}");
}

#[tokio::test]
async fn a_provider_that_never_answers_times_out() {
    let deadline = Duration::from_millis(200);
    let provider = bounded_provider(pending_provider, deadline);
    let started = Instant::now();
    // O `timeout` de fora só impede o teste de travar sobre o esqueleto; a asserção é o resultado.
    let result = tokio::time::timeout(GUARD, provider()).await.expect("the deadline did not fire");
    assert_eq!(result, Err(unavailable(io::ErrorKind::TimedOut)));
    // Limite dos dois lados: não menos que o prazo pedido, nem 5 vezes ele (folga larga para runner
    // lento); que o prazo usado é o pedido, e não um fixo, quem prova é `the_provider_uses_the_deadline_it_was_given`.
    let elapsed = started.elapsed();
    assert!(elapsed >= deadline && elapsed < Duration::from_secs(1), "{elapsed:?}");
}

#[tokio::test]
async fn the_deadline_counts_per_call_not_since_the_provider_was_built() {
    // O provedor precisa ficar pendente no 1º poll (o `timeout` do tokio olha o prazo só depois
    // de dar poll no futuro, então um `ready` vence um prazo vencido): ele dorme 20 ms, cabe no
    // prazo de 200 ms por chamada e não caberia num prazo contado desde a construção (400 ms antes).
    let provider = bounded_provider(
        || async {
            tokio::time::sleep(Duration::from_millis(20)).await;
            Ok::<String, StoreError>("token".to_owned())
        },
        Duration::from_millis(200),
    );
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(provider().await, Ok("token".to_owned()));
    // e a 2ª chamada, depois de mais 400 ms, também tem o prazo inteiro (nem desde a 1ª chamada)
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(provider().await, Ok("token".to_owned()));
    // A robustez deste teste depende de o `timeout` do tokio (1.54.1) dar poll no futuro interno
    // ANTES de olhar o prazo (`timeout.rs`): um bump que inverta isso o deixaria instável sob carga.
}

#[test]
fn the_deadline_cap_is_the_documented_value() {
    // Hipótese de partida (o PR do provedor real a fixa): um valor enorme faria o `checked_add` do
    // tokio devolver `None` e o `timeout` sumir em silêncio.
    assert_eq!(MAX_PROVIDER_DEADLINE, Duration::from_secs(60));
}

fn pending_provider() -> impl std::future::Future<Output = Result<String, StoreError>> + Send {
    pending()
}

#[tokio::test]
async fn the_provider_errors_pass_through_unchanged() {
    let denied = bounded_provider(|| ready(Err::<String, _>(StoreError::Unavailable(io::ErrorKind::PermissionDenied))), GUARD);
    let down = bounded_provider(|| ready(Err::<String, _>(StoreError::Unavailable(io::ErrorKind::TimedOut))), GUARD);
    assert_eq!(denied().await, Err(unavailable(io::ErrorKind::PermissionDenied)));
    assert_eq!(down().await, Err(unavailable(io::ErrorKind::TimedOut)));
}

#[tokio::test]
async fn a_provider_cannot_pose_as_the_storage() {
    // O provedor fala com o arven, não com o armazenamento: `QuotaExceeded`, `AccountGone`,
    // `Corrupt`, `IdMismatch` e os `ErrorKind` que só o `HubStore` produz virariam "cota cheia", "backup
    // danificado" ou "objeto grande demais" na tabela, um texto falso sobre a loja. Viram
    // `Unavailable(PermissionDenied)` ("o provedor recusou"), e NÃO `InvalidData`: o `heads()` do
    // arca põe o `InvalidData` de um manifest em `rejected` (lista vazia ou truncada) em vez de
    // abortar. `ConnectionAborted` (o TLS que falhou é o do arven) vira `Other`.
    let refused = unavailable(io::ErrorKind::PermissionDenied);
    let cases: Vec<(StoreError, StoreError)> = vec![
        (StoreError::QuotaExceeded, refused.clone()),
        (StoreError::AccountGone, refused.clone()),
        (StoreError::Corrupt, refused.clone()),
        (StoreError::IdMismatch, refused.clone()),
        (unavailable(io::ErrorKind::InvalidInput), refused.clone()),
        (unavailable(io::ErrorKind::InvalidData), refused.clone()),
        (unavailable(io::ErrorKind::Unsupported), refused.clone()),
        (unavailable(io::ErrorKind::NotFound), refused.clone()),
        (unavailable(io::ErrorKind::BrokenPipe), refused.clone()),
        // um tipo que nenhuma das listas acima nomeia também é recusado
        (unavailable(io::ErrorKind::ConnectionReset), refused.clone()),
        (unavailable(io::ErrorKind::UnexpectedEof), refused.clone()),
        (unavailable(io::ErrorKind::ConnectionAborted), unavailable(io::ErrorKind::Other)),
        // a lista permitida o deixa passar e o `_` também o daria: o caso fixa o resultado, não a lista
        (unavailable(io::ErrorKind::PermissionDenied), refused.clone()),
        (unavailable(io::ErrorKind::TimedOut), unavailable(io::ErrorKind::TimedOut)),
        (unavailable(io::ErrorKind::ConnectionRefused), unavailable(io::ErrorKind::ConnectionRefused)),
        (unavailable(io::ErrorKind::Other), unavailable(io::ErrorKind::Other)),
    ];
    let mut wrong = Vec::new();
    for (from_provider, expected) in cases {
        let failing = from_provider.clone();
        let provider = bounded_provider(move || ready(Err::<String, _>(failing.clone())), GUARD);
        let result = provider().await;
        if result != Err(expected.clone()) {
            wrong.push(format!("{from_provider:?}: expected {expected:?}, got {result:?}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[tokio::test]
async fn every_call_asks_the_provider_again() {
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&calls);
    let provider = bounded_provider(
        move || {
            let n = counter.fetch_add(1, Ordering::SeqCst);
            ready(Ok::<String, StoreError>(format!("token-{n}")))
        },
        GUARD,
    );
    assert_eq!(provider().await, Ok("token-0".to_owned()));
    assert_eq!(provider().await, Ok("token-1".to_owned()));
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}
