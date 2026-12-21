//! Testes da fronteira com o `HubStore` (ADR 0013 §5 e §8, fatia ii-a parte 1b), sem rede: os
//! erros do armazenamento são montados à mão e o provedor de token é um falso. Limites que estes
//! testes NÃO provam: o `HubStore` real (status HTTP, `Retry-After`, TLS, o que ele manda ao
//! provedor depois de um `401`), que `open_hub` embrulha mesmo o provedor com `bounded_provider`
//! (o `HubStore` só chama o provedor numa requisição, e aqui não há servidor), e qualquer
//! chamador de produção (não existe nenhum).

use std::future::{pending, ready};
use std::io;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use arca_core::engine::EngineError;
use arca_core::store::StoreError;

use super::remote::{bounded_provider, open_hub, remote_engine_error, remote_store_error, MAX_TOKEN_BYTES};
use super::{heads_error, store_error, BackupError};

const SHORT: Duration = Duration::from_millis(50);
const GUARD: Duration = Duration::from_secs(5);

fn unavailable(kind: io::ErrorKind) -> StoreError {
    StoreError::Unavailable(kind)
}

fn mapped(error: &StoreError) -> BackupError {
    remote_store_error(error)
}

/// Os erros que o `HubStore` do rev `ff7cdf0` produz e o que o ADR 0013 §8 manda para cada um.
fn expected_table() -> Vec<(StoreError, BackupError)> {
    vec![
        (StoreError::QuotaExceeded, BackupError::StoreQuotaExceeded),
        (unavailable(io::ErrorKind::PermissionDenied), BackupError::StoreAccessDenied),
        (unavailable(io::ErrorKind::ConnectionAborted), BackupError::StoreSecureConnectionRefused),
        (unavailable(io::ErrorKind::TimedOut), BackupError::StoreServiceUnavailable),
        (unavailable(io::ErrorKind::ConnectionRefused), BackupError::StoreServiceUnavailable),
        (unavailable(io::ErrorKind::BrokenPipe), BackupError::StoreServiceUnavailable),
        (unavailable(io::ErrorKind::NotFound), BackupError::StoreServiceUnavailable),
        (unavailable(io::ErrorKind::Other), BackupError::StoreServiceUnavailable),
        (unavailable(io::ErrorKind::InvalidInput), BackupError::StoreObjectTooLarge),
        (unavailable(io::ErrorKind::InvalidData), BackupError::StoreResponseRefused),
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
    // O `HubStore` junta 401 e 403 em `PermissionDenied`: há um só código, e não é "sessão".
    assert_eq!(mapped(&unavailable(io::ErrorKind::PermissionDenied)), BackupError::StoreAccessDenied);
    assert_eq!(BackupError::StoreAccessDenied.code(), "BACKUP_STORE_ACCESS_DENIED");
}

#[test]
fn too_large_and_refused_response_are_different_codes() {
    let too_large = mapped(&unavailable(io::ErrorKind::InvalidInput));
    let refused = mapped(&unavailable(io::ErrorKind::InvalidData));
    assert_eq!(too_large, BackupError::StoreObjectTooLarge);
    assert_eq!(refused, BackupError::StoreResponseRefused);
    assert_ne!(too_large.code(), refused.code());
}

#[test]
fn a_failure_to_read_the_remote_is_never_an_empty_or_missing_backup() {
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
    assert_eq!(MAX_TOKEN_BYTES, 4096, "copied from the gateway (token.rs:22 at ff7cdf0)");
    assert_eq!(at_cap().await, Ok("a".repeat(MAX_TOKEN_BYTES)));
    assert_eq!(above().await, Err(unavailable(io::ErrorKind::InvalidData)));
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
    let provider = bounded_provider(pending_provider, SHORT);
    let started = Instant::now();
    // O `timeout` de fora só impede o teste de travar sobre o esqueleto; a asserção é o resultado.
    let result = tokio::time::timeout(GUARD, provider()).await.expect("the deadline did not fire");
    assert_eq!(result, Err(unavailable(io::ErrorKind::TimedOut)));
    assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());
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
