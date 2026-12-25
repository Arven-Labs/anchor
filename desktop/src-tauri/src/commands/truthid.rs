use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::{engine::general_purpose::STANDARD, Engine as _};
use rand::RngCore;
use serde::{Deserialize, Serialize};

use crate::db;
use crate::dead_drop;
use crate::ecies;
use crate::error::AppError;
use crate::lan_sweep;
use crate::pin_content_cipher;
use crate::sync_registry;
use crate::sync_snapshot_cipher;

/// Mesma faixa de portas que o TruthID Desktop tenta em
/// `desktop/src-tauri/src/local_signer_server.rs` (bloco próprio, longe do
/// LAN da Fase 13.9 e do Vite dev server) — precisa ser espelhada manualmente
/// aqui, é a única forma de descoberta (localhost, sem mDNS/broadcast).
const CANDIDATE_PORTS: [u16; 5] = [47950, 47951, 47952, 47953, 47954];

const APP_NAME: &str = "Anchor";
const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Endereço de burn — dest do sign-request de teste. value="0" e callData="0x"
/// (transferência de valor puro, sem chamar nenhuma função) fazem desta prova
/// de conceito uma UserOperation real (assinada, enviada ao bundler, com
/// userOpHash/transactionHash de verdade) sem nenhum efeito econômico.
const TEST_DEST_ADDRESS: &str = "0x000000000000000000000000000000000000dEaD";

/// Como callData é vazio, o seletor calculado a partir desta assinatura nunca
/// vai bater com os 4 primeiros bytes do callData — a tela de aprovação do
/// TruthID mostra "não verificado" + bytes crus, o comportamento correto pra
/// uma transferência sem chamada de função (não é bug desta fatia).
const TEST_FUNCTION_SIGNATURE: &str = "practiceValuationTestPing()";

/// `purpose` do `/truthid/v1/sign-message` usado pra derivar a chave de cifra
/// do snapshot (Fase 8.4, Sessão 87) — precisa bater `^[A-Za-z0-9_.-]+$`,
/// 1-64 chars, mesma regra validada dos dois lados do TruthID
/// (`sign_message.rs::is_valid_purpose` no Desktop,
/// `sign_message_approval_screen.dart::_isValidPurpose` no Mobile).
/// Determinístico e estável — nunca mudar sem migrar quem já pinou com a
/// chave derivada da versão antiga.
const SYNC_SNAPSHOT_PURPOSE: &str = "anchor-sync-snapshot-v1";

#[derive(Deserialize)]
struct PingResponse {
    version: String,
}

#[derive(Deserialize)]
struct HandshakeResponse {
    accepted: bool,
    error: Option<String>,
}

/// Tenta cada porta candidata em ordem até achar um TruthID Desktop
/// respondendo — não há descoberta de rede real, é tudo loopback.
async fn discover() -> Result<(u16, String), AppError> {
    let client = lan_sweep::local_http_client_builder()
        .timeout(Duration::from_millis(500))
        .build()?;

    for port in CANDIDATE_PORTS {
        let url = format!("http://127.0.0.1:{port}/truthid/v1/ping");
        if let Ok(resp) = client.get(&url).send().await {
            if let Ok(body) = resp.json::<PingResponse>().await {
                return Ok((port, body.version));
            }
        }
    }

    Err(AppError::TruthIdNotFound)
}

#[derive(Serialize)]
pub struct TruthIdHandshakeResult {
    port: u16,
    desktop_version: String,
    accepted: bool,
}

#[tauri::command]
pub async fn test_truthid_connection() -> Result<TruthIdHandshakeResult, AppError> {
    let (port, desktop_version) = discover().await?;

    let client = lan_sweep::local_http_client_builder().build()?;
    let url = format!("http://127.0.0.1:{port}/truthid/v1/handshake");
    let body: HandshakeResponse = client
        .post(&url)
        .json(&serde_json::json!({ "appName": APP_NAME, "appVersion": APP_VERSION }))
        .send()
        .await?
        .json()
        .await?;

    if !body.accepted {
        return Err(AppError::TruthId(
            body.error.unwrap_or_else(|| "handshake rejected".to_string()),
        ));
    }

    Ok(TruthIdHandshakeResult { port, desktop_version, accepted: true })
}

// Formato de fio (o JSON que chega de fora: `SignRequestResponse` do TruthID
// Desktop via loopback, `desktop/src-tauri/src/sign_request.rs`, e o
// resultado que o Mobile entrega via LAN/dead-drop cross-device,
// `sign_request_approval_screen.dart::_deliver`) — sempre camelCase
// (`userOpHash`/`transactionHash`). Convertido pra `TruthIdSignResult`
// antes de voltar pro frontend via Tauri: **achado real desta sessão** —
// dar `rename_all = "camelCase"` direto em `TruthIdSignResult` (como uma
// sessão anterior tinha feito) também muda a serialização de volta pro
// Tauri/JS, mas o frontend (`TruthIdPanel.tsx`) lê `user_op_hash`/
// `transaction_hash` em snake_case (mesmo padrão que `TruthIdHandshakeResult`
// já usa) — os dois lados desta struct (desserializar o JSON alheio vs
// serializar de volta pro Tauri) precisam de convenções de nome diferentes,
// por isso são dois tipos diferentes agora. Só foi pego testando de
// verdade com um celular físico: `cargo test`/`tsc` nunca teriam pego,
// porque nenhum dos dois lados sozinho está "errado" — só a combinação dos
// dois é que quebra silenciosamente (os campos são `Option<T>`, então uma
// chave ausente nunca gera erro de parse, só vira `None`/`undefined`).
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TruthIdWireResult {
    status: String,
    user_op_hash: Option<String>,
    transaction_hash: Option<String>,
    error: Option<String>,
}

impl From<TruthIdWireResult> for TruthIdSignResult {
    fn from(wire: TruthIdWireResult) -> Self {
        TruthIdSignResult {
            status: wire.status,
            user_op_hash: wire.user_op_hash,
            transaction_hash: wire.transaction_hash,
            error: wire.error,
        }
    }
}

#[derive(Serialize)]
pub struct TruthIdSignResult {
    status: String,
    user_op_hash: Option<String>,
    transaction_hash: Option<String>,
    error: Option<String>,
}

#[tauri::command]
pub async fn send_test_sign_request() -> Result<TruthIdSignResult, AppError> {
    let (port, _) = discover().await?;

    // Margem sobre o timeout de 5min que o próprio TruthID já aplica no
    // handler HTTP (ver sign_request.rs, SIGN_REQUEST_TIMEOUT) — este client
    // só não pode expirar antes dele.
    let client = lan_sweep::local_http_client_builder()
        .timeout(Duration::from_secs(310))
        .build()?;
    let url = format!("http://127.0.0.1:{port}/truthid/v1/sign-request");
    let result: TruthIdWireResult = client
        .post(&url)
        .json(&serde_json::json!({
            "appName": APP_NAME,
            "dest": TEST_DEST_ADDRESS,
            "value": "0",
            "callData": "0x",
            "functionSignature": TEST_FUNCTION_SIGNATURE,
        }))
        .send()
        .await?
        .json()
        .await?;

    Ok(result.into())
}

/// Assinatura da função pro campo `functionSignature` do `/sign-request` —
/// precisa bater exatamente com `updateRecord(string calldata cid, bytes32
/// contentHash)` do contrato, senão o TruthID mostra "não verificado" na tela
/// de aprovação (mesmo mecanismo de checagem que `TEST_FUNCTION_SIGNATURE` já
/// exercita de propósito com um mismatch).
const UPDATE_RECORD_FUNCTION_SIGNATURE: &str = "updateRecord(string,bytes32)";

/// Fase 8.2 — escrita do CID de sync via o canal delegado do TruthID, só o
/// caso "mesma máquina" (reaproveita `discover()`, igual `send_test_sign_request`).
/// O CID/hash usados aqui ainda são inseridos manualmente na UI — gerar isso
/// de verdade (cifrar + subir pro IPFS) é a Fase 8.3/8.4, não esta fatia.
#[tauri::command]
pub async fn update_sync_record(
    cid: String,
    content_hash: String,
) -> Result<TruthIdSignResult, AppError> {
    let parsed_hash = sync_registry::parse_content_hash(&content_hash)?;
    let calldata = sync_registry::build_update_record_calldata(&cid, parsed_hash);

    let (port, _) = discover().await?;

    let client = lan_sweep::local_http_client_builder()
        .timeout(Duration::from_secs(310))
        .build()?;
    let url = format!("http://127.0.0.1:{port}/truthid/v1/sign-request");
    let result: TruthIdWireResult = client
        .post(&url)
        .json(&serde_json::json!({
            "appName": APP_NAME,
            "dest": sync_registry::SYNC_REGISTRY_ADDRESS,
            "value": "0",
            "callData": format!("0x{}", hex::encode(&calldata)),
            "functionSignature": UPDATE_RECORD_FUNCTION_SIGNATURE,
        }))
        .send()
        .await?
        .json()
        .await?;

    Ok(result.into())
}

// Formato de fio da resposta de `/truthid/v1/pin` (`PinResponse` em
// `pin.rs` do TruthID) — mesmo motivo de dois tipos separados que
// `TruthIdWireResult`/`TruthIdSignResult` já têm (campos ausentes viram
// `None` silenciosamente, então a convenção de nome de cada lado precisa
// bater com quem lê/escreve, camelCase vindo de fora vs snake_case indo
// pro Tauri/JS).
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PinWireResult {
    status: String,
    cid: Option<String>,
    content_hash: Option<String>,
    providers_ok: Option<Vec<String>>,
    providers_failed: Option<Vec<String>>,
    error: Option<String>,
}

#[derive(Serialize)]
pub struct PinResult {
    status: String,
    cid: Option<String>,
    content_hash: Option<String>,
    providers_ok: Option<Vec<String>>,
    providers_failed: Option<Vec<String>>,
    error: Option<String>,
}

impl From<PinWireResult> for PinResult {
    fn from(wire: PinWireResult) -> Self {
        PinResult {
            status: wire.status,
            cid: wire.cid,
            content_hash: wire.content_hash,
            providers_ok: wire.providers_ok,
            providers_failed: wire.providers_failed,
            error: wire.error,
        }
    }
}

// Formato de fio da resposta de `/truthid/v1/sign-message` (mesmo shape nos
// dois transportes — loopback, `sign_message.rs` do TruthID, e cross-device,
// `_deliver` em `sign_message_approval_screen.dart` do TruthID Mobile) —
// mesmo motivo de dois tipos separados que `TruthIdWireResult`/
// `TruthIdSignResult` já têm.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SignMessageWireResult {
    status: String,
    message: Option<String>,
    signature: Option<String>,
    error: Option<String>,
}

#[derive(Serialize)]
pub struct SignMessageResult {
    status: String,
    message: Option<String>,
    signature: Option<String>,
    error: Option<String>,
}

impl From<SignMessageWireResult> for SignMessageResult {
    fn from(wire: SignMessageWireResult) -> Self {
        SignMessageResult {
            status: wire.status,
            message: wire.message,
            signature: wire.signature,
            error: wire.error,
        }
    }
}

/// Decodifica a assinatura hex devolvida por `/truthid/v1/sign-message`
/// (tolera prefixo `0x` opcional, mesmo padrão de
/// `sync_registry::parse_content_hash`) e deriva a chave de cifra do
/// snapshot — helper compartilhado pelo caminho loopback
/// (`derive_sync_snapshot_key_loopback`) e pelo cross-device (`push_pin_content`,
/// que recebe a assinatura já resolvida pelo frontend via
/// `await_cross_device_sign_message_response`).
fn signature_hex_to_snapshot_key(signature_hex: &str) -> Result<[u8; 32], AppError> {
    let bytes = hex::decode(signature_hex.trim_start_matches("0x"))
        .map_err(|e| AppError::TruthId(format!("invalid signature hex: {e}")))?;
    Ok(sync_snapshot_cipher::derive_key(&bytes))
}

/// Fase 8.4 — pede a assinatura de `/truthid/v1/sign-message` via o canal
/// loopback (mesma máquina, reaproveita `discover()`) e deriva a chave de
/// cifra do snapshot. Determinístico: a mesma `purpose` sempre deriva a mesma
/// chave pra uma dada identidade, então não há nada a persistir aqui — só
/// pedir de novo quando precisar.
pub(crate) async fn derive_sync_snapshot_key_loopback() -> Result<[u8; 32], AppError> {
    let (port, _) = discover().await?;

    let client = lan_sweep::local_http_client_builder()
        .timeout(Duration::from_secs(310))
        .build()?;
    let url = format!("http://127.0.0.1:{port}/truthid/v1/sign-message");
    let result: SignMessageWireResult = client
        .post(&url)
        .json(&serde_json::json!({
            "appName": APP_NAME,
            "purpose": SYNC_SNAPSHOT_PURPOSE,
        }))
        .send()
        .await?
        .json()
        .await?;

    if result.status != "signed" {
        return Err(AppError::TruthId(
            result
                .error
                .unwrap_or_else(|| format!("sign-message returned status \"{}\"", result.status)),
        ));
    }
    let signature = result
        .signature
        .ok_or_else(|| AppError::TruthId("sign-message succeeded without a signature".into()))?;

    signature_hex_to_snapshot_key(&signature)
}

/// Fase 8.3 — pina os bytes reais do arquivo SQLite atual via o proxy de
/// pinning do TruthID (`/truthid/v1/pin`), que já cuida de aprovação
/// (park+approve, até 300s) e de subir pros providers configurados em
/// TruthID → Settings → Pinning. O `contentHash` devolvido já vem no mesmo
/// formato hex que `sync_registry::parse_content_hash` aceita, então o
/// resultado encaixa direto nos campos de `update_sync_record` (Fase 8.2)
/// sem conversão nenhuma.
///
/// Ler o arquivo `.db` bruto enquanto o próprio app pode ter uma conexão
/// aberta nele arrisca um snapshot inconsistente no meio de uma escrita
/// (torn read) — não há `journal_mode=WAL`/checkpoint configurado. Aceitável
/// pra uso pessoal single-user nesta fatia; pendência de robustez registrada
/// pra quando a Fase 8.5 for desenhada de verdade.
///
/// **Fase 8.4, Sessão 87**: os bytes agora são cifrados (AES-256-GCM, chave
/// derivada de `/truthid/v1/sign-message` via `derive_sync_snapshot_key_loopback`)
/// antes de pinar — o backend de armazenamento do TruthID hoje é Arweave
/// (permanente, público, irreversível), então pinar em claro não é mais
/// aceitável. Isso significa 2 aprovações sequenciais em TruthID por trás de
/// 1 clique aqui (sign-message, depois pin), não só 1 como antes.
#[tauri::command]
pub async fn pin_database_snapshot(app: tauri::AppHandle) -> Result<PinResult, AppError> {
    let bytes = tokio::fs::read(db::resolve_database_path(&app)).await?;
    let snapshot_key = derive_sync_snapshot_key_loopback().await?;
    let encrypted = sync_snapshot_cipher::encrypt(&bytes, &snapshot_key);
    let content_base64 = STANDARD.encode(&encrypted);

    let (port, _) = discover().await?;

    // Mesma margem de 310s que `send_test_sign_request`/`update_sync_record`
    // já usam sobre o timeout de park+approve do lado do TruthID (300s).
    let client = lan_sweep::local_http_client_builder()
        .timeout(Duration::from_secs(310))
        .build()?;
    let url = format!("http://127.0.0.1:{port}/truthid/v1/pin");
    let result: PinWireResult = client
        .post(&url)
        .json(&serde_json::json!({
            "appName": APP_NAME,
            "contentBase64": content_base64,
        }))
        .send()
        .await?
        .json()
        .await?;

    Ok(result.into())
}

/// Mesmo TTL que `qrPayload.ts::SESSION_TTL_MS` já usa pro pareamento do
/// Vault (extensão) — tempo suficiente pro usuário pegar o celular, escanear,
/// revisar e aprovar antes do QR expirar.
const CROSS_DEVICE_SESSION_TTL_MS: i64 = 3 * 60 * 1000;

/// Cada camada AES-256-GCM acrescenta 12 B de nonce + 16 B de tag: o corpo do `/pin` é o banco
/// mais essa soma (as duas cifragens de `push_pin_content`).
const PIN_CONTENT_OVERHEAD_BYTES: usize =
    sync_snapshot_cipher::OVERHEAD_BYTES + pin_content_cipher::OVERHEAD_BYTES;
/// Teto do banco em claro para o corpo caber no PUT de 50 MiB que o celular aceita.
const PIN_CONTENT_MAX_DB_BYTES: usize =
    lan_sweep::LAN_PUT_MAX_BODY_BYTES - PIN_CONTENT_OVERHEAD_BYTES;
/// P50: banco grande demais para o PUT do `/pin` — redação aprovada pelo dono (Sessão 525).
const PIN_CONTENT_TOO_LARGE: &str =
    "This database is too large for the TruthID app over the local network (50 MiB limit).";

/// Prazo restante da sessão cross-device, limitado ao TTL (3 min). `expires_at_ms` vem do
/// frontend: `None` recusa a sessão já vencida (ou relógio à frente); um valor gigante vira o
/// TTL. `saturating_sub` evita estouro com `i64::MIN`.
fn session_budget(expires_at_ms: i64, now_ms: i64) -> Option<Duration> {
    let remaining_ms = expires_at_ms.saturating_sub(now_ms);
    if remaining_ms <= 0 {
        return None;
    }
    Some(Duration::from_millis(
        remaining_ms.min(CROSS_DEVICE_SESSION_TTL_MS) as u64,
    ))
}

fn pin_database_within_lan_cap(db_len: u64) -> Result<(), AppError> {
    if db_len <= PIN_CONTENT_MAX_DB_BYTES as u64 {
        Ok(())
    } else {
        Err(AppError::TruthId(PIN_CONTENT_TOO_LARGE.to_string()))
    }
}

/// Prazo monotônico da sessão: recusa `expires_at_ms` já vencido com a mensagem de timeout do
/// comando; um valor no futuro é limitado por [`session_budget`].
fn session_deadline(
    expires_at_ms: i64,
    now_ms: i64,
    timeout_message: &'static str,
) -> Result<Instant, AppError> {
    let budget = session_budget(expires_at_ms, now_ms)
        .ok_or_else(|| AppError::TruthId(timeout_message.to_string()))?;
    Ok(Instant::now() + budget)
}

/// Intervalo entre passadas de varredura LAN — o celular só começa a servir
/// depois que o usuário aprovar (e, no caso do sign-request, depois que a
/// UserOperation terminar de executar, até ~60s), então uma única passada
/// logo após mostrar o QR quase sempre vai vazia; o chamador repete até expirar.
const SWEEP_RETRY_INTERVAL: Duration = Duration::from_secs(2);

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock before unix epoch")
        .as_millis() as i64
}

fn random_session_id() -> String {
    let mut bytes = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    hex::encode(bytes)
}

/// Schema v1 do QR de `/sign-request` cross-device — precisa bater campo a
/// campo com `_validatePayload` em
/// `mobile/lib/screens/sign_request_approval_screen.dart` (TruthID).
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SignRequestQrPayload {
    action: &'static str,
    v: u8,
    session_id: String,
    ephemeral_pub_key: String,
    expires_at: i64,
    app_name: &'static str,
    dest: &'static str,
    value: &'static str,
    call_data: &'static str,
    function_signature: &'static str,
}

#[derive(Serialize)]
pub struct CrossDeviceSession {
    session_id: String,
    ephemeral_priv_key_hex: String,
    expires_at_ms: i64,
    qr_payload_json: String,
}

/// Gera uma nova sessão cross-device de `/sign-request`: par efêmero (ECIES),
/// `sessionId` aleatório e o JSON do QR pra o frontend renderizar. Não fala
/// com a rede — só monta o convite. Quem varre a LAN esperando a resposta do
/// celular é `await_cross_device_sign_request_response`, chamado em seguida
/// pelo frontend assim que o QR aparece na tela. Reusa as mesmas constantes
/// `TEST_DEST_ADDRESS`/`TEST_FUNCTION_SIGNATURE` da PoC loopback
/// (`send_test_sign_request`) — mesma transferência de valor zero pro
/// endereço de burn, sem efeito econômico, mesma decisão da Sessão 103.
#[tauri::command]
pub fn create_cross_device_sign_request() -> Result<CrossDeviceSession, AppError> {
    let session_id = random_session_id();
    let (ephemeral_priv_key_hex, ephemeral_pub_key_hex) = ecies::generate_ephemeral_keypair();
    let expires_at_ms = now_ms() + CROSS_DEVICE_SESSION_TTL_MS;

    let payload = SignRequestQrPayload {
        action: "truthid-sign-request",
        v: 1,
        session_id: session_id.clone(),
        ephemeral_pub_key: ephemeral_pub_key_hex,
        expires_at: expires_at_ms,
        app_name: APP_NAME,
        dest: TEST_DEST_ADDRESS,
        value: "0",
        call_data: "0x",
        function_signature: TEST_FUNCTION_SIGNATURE,
    };
    let qr_payload_json =
        serde_json::to_string(&payload).map_err(|e| AppError::TruthId(e.to_string()))?;

    Ok(CrossDeviceSession {
        session_id,
        ephemeral_priv_key_hex,
        expires_at_ms,
        qr_payload_json,
    })
}

/// Intervalo entre tentativas de dead-drop — bem mais espaçado que a LAN
/// (`SWEEP_RETRY_INTERVAL`, 2s): a propagação de IPNS leva até ~1-2min, e
/// bater num gateway público a cada 2s seria agressivo demais. Mesma ordem
/// de grandeza do `chrome.alarms` da extensão (1/min), um pouco mais
/// frequente porque a sessão inteira aqui dura só 3min, não indefinidamente.
const DEAD_DROP_RETRY_INTERVAL: Duration = Duration::from_secs(20);

fn decrypt_and_parse_result(
    blob: &[u8],
    ephemeral_priv_key_hex: &str,
) -> Result<TruthIdSignResult, AppError> {
    let plaintext = ecies::decrypt(blob, ephemeral_priv_key_hex).map_err(AppError::TruthId)?;
    let wire: TruthIdWireResult =
        serde_json::from_slice(&plaintext).map_err(|e| AppError::TruthId(e.to_string()))?;
    Ok(wire.into())
}

/// A dica do app existe porque um celular anterior à 2.2.11 não atende o código que a URL da
/// rede local leva (`lan_sweep::lan_session_token`): sem resposta pelo dead-drop, o sintoma é só
/// o prazo estourado.
const PHONE_RESPOND_TIMEOUT: &str = "timed out waiting for the phone to respond. If the phone is on the same network, check that the TruthID app is version 2.2.11 or newer.";
/// P50: o PUT do `/pin` só conta entrega com `X-TruthID-Ack`, que versões até a 2.2.11 não mandam.
const PHONE_RECEIVE_TIMEOUT: &str = "timed out waiting for the phone to confirm it received the content. If the phone is on the same network, check that the TruthID app is updated to the latest version (2.2.11 and older do not confirm receipt).";
/// Sessão já vencida na entrada ou ack válido que chegou depois do deadline: nos dois a
/// confirmação não foi contada a tempo, então o texto não fala do app nem de espera do envio.
const PIN_SESSION_EXPIRED: &str = "The session expired before the phone's receipt was confirmed.";
/// Sem a dica: esta espera só começa depois de o envio ter sido aceito pelo código novo.
const PIN_RESPOND_TIMEOUT: &str = "timed out waiting for the phone to respond";

/// Varre a LAN repetidamente (portas `lan_sweep::CANDIDATE_PORTS`, mesmo
/// bloco que `RemoteSignerLanServer` do Mobile usa) e, em paralelo com
/// cadência bem mais espaçada, tenta o dead-drop IPFS/IPNS
/// (`dead_drop::try_fetch_dead_drop`) — os dois transportes que o Mobile já
/// tenta em paralelo ao entregar a resposta (`sign_request_approval_screen.dart`).
/// O primeiro que achar um blob decide; nenhum dos dois é obrigatório (o
/// Mobile publica o dead-drop best-effort, sem provider Kubo configurado ele
/// nem tenta). Decifra o blob ECIES com a chave efêmera privada gerada por
/// `create_cross_device_sign_request` e decodifica o mesmo formato de
/// `TruthIdSignResult` que o canal loopback já usa — os dois transportes
/// carregam exatamente o mesmo blob ECIES, sem envelope extra.
#[tauri::command]
pub async fn await_cross_device_sign_request_response(
    session_id: String,
    ephemeral_priv_key_hex: String,
    expires_at_ms: i64,
) -> Result<TruthIdSignResult, AppError> {
    let deadline = session_deadline(expires_at_ms, now_ms(), PHONE_RESPOND_TIMEOUT)?;
    let lan_client = lan_sweep::local_http_client_builder().build()?;
    let gateway_client = reqwest::Client::new();
    let mut next_dead_drop_attempt = Instant::now();

    loop {
        if Instant::now() >= deadline {
            return Err(AppError::TruthId(PHONE_RESPOND_TIMEOUT.to_string()));
        }
        if let Some(blob) = lan_sweep::sweep_once(&session_id, &lan_client).await {
            return decrypt_and_parse_result(&blob, &ephemeral_priv_key_hex);
        }

        let now = Instant::now();
        if now >= deadline {
            return Err(AppError::TruthId(PHONE_RESPOND_TIMEOUT.to_string()));
        }
        if now >= next_dead_drop_attempt {
            if let Some(blob) = dead_drop::try_fetch_dead_drop(&session_id, &gateway_client).await {
                return decrypt_and_parse_result(&blob, &ephemeral_priv_key_hex);
            }
            next_dead_drop_attempt = Instant::now() + DEAD_DROP_RETRY_INTERVAL;
        }

        let now = Instant::now();
        tokio::time::sleep(SWEEP_RETRY_INTERVAL.min(deadline.saturating_duration_since(now))).await;
    }
}

/// Schema v1 do QR de `/sign-message` cross-device (Fase 8.4, Sessão 87) —
/// precisa bater campo a campo com `_validatePayload` em
/// `mobile/lib/screens/sign_message_approval_screen.dart` (TruthID),
/// confirmado lendo o código de lá antes de codar (achado real de sessões
/// anteriores: contrato de wire cross-repo adivinhado já quebrou em
/// silêncio, ver `TruthIdWireResult`). Só carrega `purpose` — não é uma
/// UserOperation nem conteúdo a pinar.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SignMessageQrPayload {
    action: &'static str,
    v: u8,
    session_id: String,
    ephemeral_pub_key: String,
    expires_at: i64,
    app_name: &'static str,
    purpose: &'static str,
}

/// Gera uma nova sessão cross-device de `/sign-message`: par efêmero (ECIES),
/// `sessionId` aleatório e o JSON do QR — mesma estrutura de
/// `create_cross_device_sign_request`, só troca o payload. Quem varre a LAN
/// esperando a resposta é `await_cross_device_sign_message_response`, chamado
/// em seguida pelo frontend assim que o QR aparece. A `purpose` é sempre
/// `SYNC_SNAPSHOT_PURPOSE` — esta fatia só usa `/sign-message` pra derivar a
/// chave de cifra do snapshot, não é um mecanismo genérico ainda.
#[tauri::command]
pub fn create_cross_device_sign_message_request() -> Result<CrossDeviceSession, AppError> {
    let session_id = random_session_id();
    let (ephemeral_priv_key_hex, ephemeral_pub_key_hex) = ecies::generate_ephemeral_keypair();
    let expires_at_ms = now_ms() + CROSS_DEVICE_SESSION_TTL_MS;

    let payload = SignMessageQrPayload {
        action: "truthid-sign-message",
        v: 1,
        session_id: session_id.clone(),
        ephemeral_pub_key: ephemeral_pub_key_hex,
        expires_at: expires_at_ms,
        app_name: APP_NAME,
        purpose: SYNC_SNAPSHOT_PURPOSE,
    };
    let qr_payload_json =
        serde_json::to_string(&payload).map_err(|e| AppError::TruthId(e.to_string()))?;

    Ok(CrossDeviceSession {
        session_id,
        ephemeral_priv_key_hex,
        expires_at_ms,
        qr_payload_json,
    })
}

fn decrypt_and_parse_sign_message_result(
    blob: &[u8],
    ephemeral_priv_key_hex: &str,
) -> Result<SignMessageResult, AppError> {
    let plaintext = ecies::decrypt(blob, ephemeral_priv_key_hex).map_err(AppError::TruthId)?;
    let wire: SignMessageWireResult =
        serde_json::from_slice(&plaintext).map_err(|e| AppError::TruthId(e.to_string()))?;
    Ok(wire.into())
}

/// Espera a aprovação/rejeição do celular pro `/sign-message` cross-device —
/// cópia estrutural exata de `await_cross_device_sign_request_response`, só
/// troca o tipo de resultado. O `signature` devolvido (quando `status ==
/// "signed"`) é repassado pelo frontend pro `push_pin_content`, que deriva a
/// mesma chave que o caminho loopback derivaria (`signature_hex_to_snapshot_key`).
#[tauri::command]
pub async fn await_cross_device_sign_message_response(
    session_id: String,
    ephemeral_priv_key_hex: String,
    expires_at_ms: i64,
) -> Result<SignMessageResult, AppError> {
    let deadline = session_deadline(expires_at_ms, now_ms(), PHONE_RESPOND_TIMEOUT)?;
    let lan_client = lan_sweep::local_http_client_builder().build()?;
    let gateway_client = reqwest::Client::new();
    let mut next_dead_drop_attempt = Instant::now();

    loop {
        if Instant::now() >= deadline {
            return Err(AppError::TruthId(PHONE_RESPOND_TIMEOUT.to_string()));
        }
        if let Some(blob) = lan_sweep::sweep_once(&session_id, &lan_client).await {
            return decrypt_and_parse_sign_message_result(&blob, &ephemeral_priv_key_hex);
        }

        let now = Instant::now();
        if now >= deadline {
            return Err(AppError::TruthId(PHONE_RESPOND_TIMEOUT.to_string()));
        }
        if now >= next_dead_drop_attempt {
            if let Some(blob) = dead_drop::try_fetch_dead_drop(&session_id, &gateway_client).await {
                return decrypt_and_parse_sign_message_result(&blob, &ephemeral_priv_key_hex);
            }
            next_dead_drop_attempt = Instant::now() + DEAD_DROP_RETRY_INTERVAL;
        }

        let now = Instant::now();
        tokio::time::sleep(SWEEP_RETRY_INTERVAL.min(deadline.saturating_duration_since(now))).await;
    }
}

/// Schema v1 do QR de `/pin` cross-device — precisa bater campo a campo com
/// `_validatePayload` em `mobile/lib/screens/pin_approval_screen.dart`
/// (TruthID). Diferente do `/sign-request`, não carrega `dest`/`value`/
/// `callData`/`functionSignature` — não é uma UserOperation.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PinRequestQrPayload {
    action: &'static str,
    v: u8,
    session_id: String,
    ephemeral_pub_key: String,
    expires_at: i64,
    app_name: &'static str,
}

/// Gera uma nova sessão cross-device de `/pin`: par efêmero (ECIES, usado só
/// pra decifrar o resultado na fase 2 — a fase 1, empurrar o conteúdo, usa
/// uma chave simétrica derivada do `sessionId`, ver `pin_content_cipher.rs`),
/// `sessionId` aleatório e o JSON do QR. Não fala com a rede — quem empurra o
/// conteúdo é `push_pin_content` e quem espera o resultado é
/// `await_cross_device_pin_response`, ambos chamados em seguida pelo
/// frontend assim que o QR aparece na tela.
#[tauri::command]
pub fn create_cross_device_pin_request() -> Result<CrossDeviceSession, AppError> {
    let session_id = random_session_id();
    let (ephemeral_priv_key_hex, ephemeral_pub_key_hex) = ecies::generate_ephemeral_keypair();
    let expires_at_ms = now_ms() + CROSS_DEVICE_SESSION_TTL_MS;

    let payload = PinRequestQrPayload {
        action: "truthid-pin",
        v: 1,
        session_id: session_id.clone(),
        ephemeral_pub_key: ephemeral_pub_key_hex,
        expires_at: expires_at_ms,
        app_name: APP_NAME,
    };
    let qr_payload_json =
        serde_json::to_string(&payload).map_err(|e| AppError::TruthId(e.to_string()))?;

    Ok(CrossDeviceSession {
        session_id,
        ephemeral_priv_key_hex,
        expires_at_ms,
        qr_payload_json,
    })
}

/// Fase 1 do `/pin` cross-device: lê o snapshot atual do banco (mesmo passo,
/// e mesma ressalva de torn-read sem `WAL`/checkpoint, que
/// `pin_database_snapshot` já tem), cifra em **duas camadas** e empurra o
/// blob pro celular varrendo a LAN repetidamente (`lan_sweep::sweep_push_once`,
/// portas `48050-48054`, mesmo bloco que `RemoteSignerLanServer.receiveOnce`
/// no Mobile escuta). O celular só sobe esse servidor depois de escanear o
/// QR, então a 1ª passada quase sempre falha — o loop repete até aceitar ou
/// expirar, mesmo padrão de `await_cross_device_sign_request_response`.
/// Sem dead-drop nesta fase: publicar no IPFS já exigiria o próprio acesso
/// de pin que está sendo concedido, seria circular.
///
/// **Fase 8.4, Sessão 87**: `snapshot_signature_hex` vem da assinatura que o
/// frontend já obteve via `await_cross_device_sign_message_response` (1º QR,
/// escaneado antes deste) — deriva a mesma chave que o caminho loopback
/// derivaria (`signature_hex_to_snapshot_key`) e cifra os bytes do banco com
/// ela primeiro (`sync_snapshot_cipher::encrypt`, at rest). **Só depois**
/// essa camada já cifrada é cifrada de novo com a chave simétrica derivada do
/// `sessionId` do QR de pin (`pin_content_cipher::encrypt`, só transporte) —
/// o celular decifra unicamente a camada de transporte e pina o blob ainda
/// cifrado at-rest, sem nunca ver a chave real nem o conteúdo em claro.
#[tauri::command]
pub async fn push_pin_content(
    app: tauri::AppHandle,
    session_id: String,
    expires_at_ms: i64,
    snapshot_signature_hex: String,
) -> Result<(), AppError> {
    let remaining_ms = expires_at_ms.saturating_sub(now_ms());
    if remaining_ms <= 0 {
        return Err(AppError::TruthId(PIN_SESSION_EXPIRED.to_string()));
    }
    let budget_ms = remaining_ms.min(CROSS_DEVICE_SESSION_TTL_MS) as u64;
    let deadline = std::time::Instant::now() + Duration::from_millis(budget_ms);

    let db_path = db::resolve_database_path(&app);
    if let Ok(metadata) = tokio::fs::metadata(&db_path).await {
        pin_database_within_lan_cap(metadata.len())?;
    }
    let bytes = tokio::fs::read(&db_path).await?;
    pin_database_within_lan_cap(bytes.len() as u64)?;
    let snapshot_key = signature_hex_to_snapshot_key(&snapshot_signature_hex)?;
    let at_rest_encrypted = sync_snapshot_cipher::encrypt(&bytes, &snapshot_key);

    let transport_key =
        pin_content_cipher::derive_pin_content_key(&session_id).map_err(AppError::TruthId)?;
    let encrypted = pin_content_cipher::encrypt(&at_rest_encrypted, &transport_key);

    let client = lan_sweep::local_http_client_builder().build()?;
    loop {
        if lan_sweep::sweep_push_once(&session_id, &encrypted, &client, deadline).await {
            if std::time::Instant::now() >= deadline {
                return Err(AppError::TruthId(PIN_SESSION_EXPIRED.to_string()));
            }
            return Ok(());
        }

        let now = std::time::Instant::now();
        if now >= deadline {
            return Err(AppError::TruthId(PHONE_RECEIVE_TIMEOUT.to_string()));
        }

        tokio::time::sleep(SWEEP_RETRY_INTERVAL.min(deadline.saturating_duration_since(now))).await;
    }
}

fn decrypt_and_parse_pin_result(
    blob: &[u8],
    ephemeral_priv_key_hex: &str,
) -> Result<PinResult, AppError> {
    let plaintext = ecies::decrypt(blob, ephemeral_priv_key_hex).map_err(AppError::TruthId)?;
    let wire: PinWireResult =
        serde_json::from_slice(&plaintext).map_err(|e| AppError::TruthId(e.to_string()))?;
    Ok(wire.into())
}

/// Fase 2 do `/pin` cross-device: espera a aprovação/rejeição do celular, com
/// o mesmo par de transportes (LAN + dead-drop IPFS/IPNS) e a mesma decifra
/// ECIES que `await_cross_device_sign_request_response` já usa — cópia
/// estrutural exata, só troca o tipo de resultado (`PinWireResult`/
/// `PinResult` em vez de `TruthIdWireResult`/`TruthIdSignResult`).
#[tauri::command]
pub async fn await_cross_device_pin_response(
    session_id: String,
    ephemeral_priv_key_hex: String,
    expires_at_ms: i64,
) -> Result<PinResult, AppError> {
    let deadline = session_deadline(expires_at_ms, now_ms(), PIN_RESPOND_TIMEOUT)?;
    let lan_client = lan_sweep::local_http_client_builder().build()?;
    let gateway_client = reqwest::Client::new();
    let mut next_dead_drop_attempt = Instant::now();

    loop {
        if Instant::now() >= deadline {
            return Err(AppError::TruthId(PIN_RESPOND_TIMEOUT.to_string()));
        }
        if let Some(blob) = lan_sweep::sweep_once(&session_id, &lan_client).await {
            return decrypt_and_parse_pin_result(&blob, &ephemeral_priv_key_hex);
        }

        let now = Instant::now();
        if false && now >= deadline {
            return Err(AppError::TruthId(PIN_RESPOND_TIMEOUT.to_string()));
        }
        if now >= next_dead_drop_attempt {
            if let Some(blob) = dead_drop::try_fetch_dead_drop(&session_id, &gateway_client).await {
                return decrypt_and_parse_pin_result(&blob, &ephemeral_priv_key_hex);
            }
            next_dead_drop_attempt = Instant::now() + DEAD_DROP_RETRY_INTERVAL;
        }

        let now = Instant::now();
        tokio::time::sleep(SWEEP_RETRY_INTERVAL.min(deadline.saturating_duration_since(now))).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phone_timeout_messages_suggest_updating_the_truthid_app() {
        assert_eq!(
            PIN_RESPOND_TIMEOUT,
            "timed out waiting for the phone to respond"
        );
        assert_eq!(
            (PHONE_RESPOND_TIMEOUT, PHONE_RECEIVE_TIMEOUT),
            (
                "timed out waiting for the phone to respond. If the phone is on the same network, check that the TruthID app is version 2.2.11 or newer.",
                "timed out waiting for the phone to confirm it received the content. If the phone is on the same network, check that the TruthID app is updated to the latest version (2.2.11 and older do not confirm receipt)."
            )
        );
    }

    const SOURCE: &str = include_str!("truthid.rs");

    fn production_source() -> &'static str {
        SOURCE.split("#[cfg(test)]").next().unwrap_or(SOURCE)
    }

    fn function_body<'a>(source: &'a str, name: &str) -> &'a str {
        let needle = format!("fn {name}(");
        let start = source
            .find(&needle)
            .unwrap_or_else(|| panic!("fn {name} not found in truthid.rs"));
        let end = source[start..]
            .find("\n}\n")
            .map(|offset| start + offset + 3)
            .unwrap_or(source.len());
        &source[start..end]
    }

    /// Os canais locais (loopback e varredura LAN) usam o builder sem redirect e sem proxy do
    /// ambiente; o dead-drop (gateway HTTPS `ipfs.io`) continua com o cliente padrão.
    #[test]
    fn the_local_channels_use_the_hardened_client_builder() {
        let production = production_source();
        assert!(production.contains("#[tauri::command]"), "control: production slice");
        assert!(
            !production.contains("reqwest::Client::builder()"),
            "builder with default redirect/proxy in production"
        );
        assert!(
            !production.contains("reqwest::ClientBuilder::new"),
            "default client builder in production"
        );
        assert!(!production.contains("reqwest::get("), "reqwest::get in production");
        assert_eq!(
            production.matches("lan_sweep::local_http_client_builder()").count(),
            10,
            "local client builder call sites"
        );
        assert_eq!(
            production.matches("reqwest::Client::new()").count(),
            3,
            "gateway clients"
        );

        for name in [
            "discover",
            "test_truthid_connection",
            "send_test_sign_request",
            "update_sync_record",
            "derive_sync_snapshot_key_loopback",
            "pin_database_snapshot",
            "push_pin_content",
        ] {
            let body = function_body(production, name);
            assert!(
                body.contains("lan_sweep::local_http_client_builder()"),
                "{name} does not use the local client builder"
            );
            assert!(
                !body.contains("reqwest::Client::new()"),
                "{name} builds a default client"
            );
        }

        for name in [
            "await_cross_device_sign_request_response",
            "await_cross_device_sign_message_response",
            "await_cross_device_pin_response",
        ] {
            let body = function_body(production, name);
            assert!(
                body.contains("lan_client = lan_sweep::local_http_client_builder()"),
                "{name}: LAN client"
            );
            assert!(
                body.contains("gateway_client = reqwest::Client::new()"),
                "{name}: gateway client"
            );
            assert!(
                body.contains("sweep_once(&session_id, &lan_client)"),
                "{name}: sweep must use the LAN client"
            );
            assert!(
                body.contains("try_fetch_dead_drop(&session_id, &gateway_client)"),
                "{name}: dead-drop keeps the gateway client"
            );
        }

        // Controle: uma função que não fala com a rede não tem cliente nenhum.
        let offline = function_body(production, "create_cross_device_sign_request");
        assert!(!offline.contains("reqwest::Client"), "control: offline function");

        // O prazo do PUT é monotônico e vem do restante da sessão, limitado ao TTL e
        // validado contra o relógio do sistema antes de ler o banco.
        let push = function_body(production, "push_pin_content");
        for expected in [
            "let remaining_ms = expires_at_ms.saturating_sub(now_ms());",
            "if remaining_ms <= 0",
            "let budget_ms = remaining_ms.min(CROSS_DEVICE_SESSION_TTL_MS) as u64;",
            "let deadline = std::time::Instant::now() + Duration::from_millis(budget_ms);",
            "sweep_push_once(&session_id, &encrypted, &client, deadline)",
            "Instant::now() >= deadline",
        ] {
            assert!(push.contains(expected), "push_pin_content missing: {expected}");
        }
        assert!(
            push.find("if remaining_ms <= 0").unwrap() < push.find("tokio::fs::read").unwrap(),
            "the expired session must be refused before reading the database"
        );
    }

    /// P50: o corpo do `/pin` é o banco + 56 B (duas camadas AES-256-GCM, 28 B cada) e o
    /// celular recusa PUT acima de 50 MiB (`RemoteSignerLanServer.maxPutBodyBytes`); o
    /// comando recusa o arquivo antes de lê-lo inteiro (metadata) e de novo o que leu (pode ter
    /// crescido), antes de cifrar e varrer — em vez de levar 413 até o timeout.
    #[test]
    fn push_pin_content_refuses_an_oversized_database_before_encrypting_and_sweeping() {
        let production = production_source();
        let push = function_body(production, "push_pin_content");
        let metadata_guard = push
            .find("pin_database_within_lan_cap(metadata.len())?")
            .expect("push_pin_content must refuse an oversized file from its metadata");
        let read = push
            .find("tokio::fs::read(&db_path).await?")
            .expect("push_pin_content must read the database");
        let guard = push
            .find("pin_database_within_lan_cap(bytes.len() as u64)?")
            .expect("push_pin_content must check the size cap after reading");
        let encrypt = push
            .find("sync_snapshot_cipher::encrypt")
            .expect("push_pin_content encrypts the database");
        let sweep = push
            .find("sweep_push_once")
            .expect("push_pin_content sweeps the LAN");
        assert!(
            metadata_guard < read,
            "metadata cap check must run before reading the whole database"
        );
        assert!(
            read < guard,
            "cap check must run after reading the database"
        );
        assert!(guard < encrypt, "cap check must run before encrypting");
        assert!(guard < sweep, "cap check must run before sweeping the LAN");
    }

    #[test]
    fn the_await_commands_validate_and_cap_the_session_deadline() {
        let production = production_source();
        for (name, timeout) in [
            (
                "await_cross_device_sign_request_response",
                "PHONE_RESPOND_TIMEOUT",
            ),
            (
                "await_cross_device_sign_message_response",
                "PHONE_RESPOND_TIMEOUT",
            ),
            ("await_cross_device_pin_response", "PIN_RESPOND_TIMEOUT"),
        ] {
            let body = function_body(production, name);
            let call =
                format!("let deadline = session_deadline(expires_at_ms, now_ms(), {timeout})?;");
            let deadline_at = body
                .find(&call)
                .unwrap_or_else(|| panic!("{name}: expires_at_ms must go through {call}"));
            let client = body
                .find("local_http_client_builder()")
                .unwrap_or_else(|| panic!("{name}: missing local client"));
            let loop_start = body.find("loop {").expect("loop");
            assert!(
                deadline_at < client && deadline_at < loop_start,
                "{name}: the deadline must be validated before building clients or looping"
            );
            assert!(
                !body.contains("now_ms() >= expires_at_ms"),
                "{name}: raw frontend expires_at_ms must not drive the loop"
            );
            let top_check = body
                .find("if Instant::now() >= deadline")
                .unwrap_or_else(|| panic!("{name}: loop must check the deadline before sweeping"));
            let sweep = body
                .find("sweep_once(&session_id, &lan_client)")
                .expect("sweep_once");
            assert!(
                loop_start < top_check && top_check < sweep,
                "{name}: deadline must be checked at the top of the loop, before sweeping"
            );
            let pre_dead_drop = body
                .find("if now >= deadline")
                .unwrap_or_else(|| panic!("{name}: deadline must be checked before the dead drop"));
            let dead_drop = body
                .find("try_fetch_dead_drop")
                .expect("try_fetch_dead_drop");
            assert!(
                sweep < pre_dead_drop && pre_dead_drop < dead_drop,
                "{name}: deadline must be rechecked before the dead drop"
            );
            assert!(
                body.contains("SWEEP_RETRY_INTERVAL.min(deadline.saturating_duration_since(now))"),
                "{name}: sleep must not overshoot the deadline"
            );
        }
    }

    #[test]
    fn session_budget_caps_the_frontend_deadline() {
        let now = 1_000_000i64;
        let ttl = Duration::from_millis(CROSS_DEVICE_SESSION_TTL_MS as u64);
        let cases = [
            ("i64::MIN", i64::MIN, None),
            ("past", now - 1, None),
            ("now", now, None),
            ("1 ms", now + 1, Some(Duration::from_millis(1))),
            ("60 s", now + 60_000, Some(Duration::from_secs(60))),
            ("exactly TTL", now + CROSS_DEVICE_SESSION_TTL_MS, Some(ttl)),
            ("i64::MAX", i64::MAX, Some(ttl)),
        ];
        let wrong: Vec<String> = cases
            .iter()
            .filter_map(|(label, expires_at_ms, want)| {
                let got = session_budget(*expires_at_ms, now);
                (got != *want).then(|| format!("{label}: got {got:?}, want {want:?}"))
            })
            .collect();
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    #[test]
    fn session_deadline_refuses_expired_sessions_and_uses_the_session_budget() {
        for (message, expected) in [
            (PIN_RESPOND_TIMEOUT, PIN_RESPOND_TIMEOUT),
            (PHONE_RESPOND_TIMEOUT, PHONE_RESPOND_TIMEOUT),
        ] {
            let err =
                session_deadline(i64::MIN, 1_000, message).expect_err("i64::MIN should be refused");
            assert_eq!(err.to_string(), format!("TruthID error: {expected}"));
            let json = serde_json::to_value(&err).expect("AppError serializes");
            assert_eq!(json["code"].as_str(), Some("TRUTHID_ERROR"));
        }

        let now = now_ms();
        let before = Instant::now();
        let deadline =
            session_deadline(now + 60_000, now, PHONE_RESPOND_TIMEOUT).expect("60 s is valid");
        let budget = deadline.saturating_duration_since(before);
        assert!(
            budget >= Duration::from_secs(59) && budget <= Duration::from_secs(61),
            "60 s in the future must give a ~60 s monotonic budget, got {budget:?}"
        );

        let before = Instant::now();
        let deadline =
            session_deadline(i64::MAX, now, PHONE_RESPOND_TIMEOUT).expect("i64::MAX is capped");
        let budget = deadline.saturating_duration_since(before);
        let ttl = Duration::from_secs(3 * 60);
        assert!(
            budget > ttl - Duration::from_secs(2) && budget <= ttl + Duration::from_secs(1),
            "i64::MAX must be capped to the TTL, got {budget:?}"
        );
    }

    #[test]
    fn pin_database_cap_leaves_exactly_the_two_aes_gcm_overheads() {
        assert_eq!(sync_snapshot_cipher::OVERHEAD_BYTES, 28);
        assert_eq!(pin_content_cipher::OVERHEAD_BYTES, 28);
        assert_eq!(PIN_CONTENT_OVERHEAD_BYTES, 56);
        let max = 50 * 1024 * 1024 - 56;
        assert_eq!(PIN_CONTENT_MAX_DB_BYTES, max);
        assert!(pin_database_within_lan_cap(0).is_ok());
        assert!(pin_database_within_lan_cap((max - 1) as u64).is_ok());
        assert!(pin_database_within_lan_cap(max as u64).is_ok());
        assert!(pin_database_within_lan_cap(max as u64 + 1).is_err());
        assert!(pin_database_within_lan_cap(u64::MAX).is_err());
    }

    #[test]
    fn the_oversized_database_error_shows_the_approved_text_and_code() {
        assert_eq!(
            PIN_CONTENT_TOO_LARGE,
            "This database is too large for the TruthID app over the local network (50 MiB limit)."
        );
        let err = pin_database_within_lan_cap(PIN_CONTENT_MAX_DB_BYTES as u64 + 1)
            .expect_err("one byte above the cap must be refused");
        assert_eq!(
            err.to_string(),
            format!("TruthID error: {PIN_CONTENT_TOO_LARGE}")
        );
        let json = serde_json::to_value(&err).expect("AppError serializes");
        let expected_message = format!("TruthID error: {PIN_CONTENT_TOO_LARGE}");
        assert_eq!(json["code"].as_str(), Some("TRUTHID_ERROR"));
        assert_eq!(json["message"].as_str(), Some(expected_message.as_str()));
    }

    #[test]
    fn the_session_expired_error_shows_the_approved_text_and_code() {
        assert_eq!(
            PIN_SESSION_EXPIRED,
            "The session expired before the phone's receipt was confirmed."
        );
        let err = AppError::TruthId(PIN_SESSION_EXPIRED.to_string());
        assert_eq!(
            err.to_string(),
            format!("TruthID error: {PIN_SESSION_EXPIRED}")
        );
        let json = serde_json::to_value(&err).expect("AppError serializes");
        let expected_message = format!("TruthID error: {PIN_SESSION_EXPIRED}");
        assert_eq!(json["code"].as_str(), Some("TRUTHID_ERROR"));
        assert_eq!(json["message"].as_str(), Some(expected_message.as_str()));
    }

    #[test]
    fn push_pin_content_uses_the_session_expired_text_for_deadline_branches() {
        let production = production_source();
        let push = function_body(production, "push_pin_content");
        let expired = "return Err(AppError::TruthId(PIN_SESSION_EXPIRED.to_string()));";
        let mut expired_positions = push.match_indices(expired).map(|(index, _)| index);
        let first_expired = expired_positions.next().expect("first expired branch");
        let second_expired = expired_positions.next().expect("second expired branch");
        assert!(
            expired_positions.next().is_none(),
            "only the two deadline branches may use PIN_SESSION_EXPIRED"
        );
        assert_eq!(
            push.matches("return Err(AppError::TruthId(PHONE_RECEIVE_TIMEOUT.to_string()));")
                .count(),
            1,
            "only the missing-ack timeout keeps the receipt hint"
        );
        let read = push
            .find("tokio::fs::read(&db_path).await?")
            .expect("database read");
        let sweep = push.find("sweep_push_once").expect("sweep");
        let ok_return = push.find("return Ok(())").expect("success return");
        let receive_timeout = push
            .find("PHONE_RECEIVE_TIMEOUT")
            .expect("missing-ack timeout");
        assert!(
            first_expired < read,
            "the expired session must be refused before reading the database"
        );
        assert!(
            sweep < second_expired && second_expired < ok_return,
            "the valid late ack branch must say the session expired before returning Ok"
        );
        assert!(
            ok_return < receive_timeout,
            "PHONE_RECEIVE_TIMEOUT must be the missing-ack timeout after the success branch"
        );
    }
}
