use serde::Serialize;

#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error("{0}")]
    InvalidGuard(String),
    #[error("green and red boundaries must differ to define a direction")]
    EqualThresholds,
    #[error("no threshold configured for indicator '{0}'")]
    UnknownIndicator(String),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("data collector is already running")]
    CollectorBusy,
    #[error("invalid input: {0}")]
    InvalidInput(String),
    /// Uma restauração de backup já está rodando neste processo.
    #[error("a restore is already in progress")]
    RestoreBusy,
    /// O backup foi restaurado no banco, mas alguns anexos não entraram no lugar. A mensagem já
    /// vem pronta para a tela (o que aconteceu e o que fazer); sem prefixo, porque a entrada
    /// era válida.
    #[error("{0}")]
    RestoreIncomplete(String),
    #[error("database error: {0}")]
    Database(#[from] sea_orm::DbErr),
    #[error("keyring error: {0}")]
    Keyring(#[from] keyring::Error),
    #[error("HTTP request failed: {0}")]
    Http(#[from] reqwest::Error),
    #[error("could not find a TruthID Desktop instance running on this machine")]
    TruthIdNotFound,
    #[error("TruthID error: {0}")]
    TruthId(String),
    #[error("invalid address: {0}")]
    InvalidAddress(String),
    #[error("RPC error: {0}")]
    Rpc(String),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("Arweave gateway error: {0}")]
    Arweave(String),
    #[error("decryption failed: {0}")]
    Decryption(String),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("crypto data source error: {0}")]
    CryptoSource(String),
    /// Fase 26 — a fonte respondeu, mas não tem esse dado (404, ticker/série
    /// desconhecida). O chamador pula o item; é o que o Lume devolvia como 404.
    #[error("no data: {0}")]
    NoData(String),
    /// Fase 26 — a fonte não respondeu direito (rede, HTTP != 2xx, corpo
    /// ilegível). Diferente de `NoData`: vale tentar outro provider ou servir
    /// o dado antigo como `stale`.
    #[error("data provider unavailable: {0}")]
    ProviderUnavailable(String),
    /// P9 — o pacote de atualização não passou na verificação de assinatura
    /// (ou veio com assinatura ilegível). Nada foi instalado.
    #[error("update rejected: {0}")]
    UpdateRejected(String),
    /// Fase 36.2 — falha ao falar com uma wallet de hardware (Ledger). A mensagem já vem
    /// pronta para a tela (o que fazer: plugar, desbloquear, abrir o app Ethereum...).
    #[error("{0}")]
    Device(String),
    /// ADR 0009 — o comando pertence a um módulo que a pessoa desligou. O dado é o id do módulo
    /// (`alertas`, `wallet_viewer`...), para o front reagir sem ler texto.
    #[error("module '{0}' is turned off")]
    ModuleDisabled(String),
    /// ADR 0012 — falha da chave do backup. Guarda o código e o texto já prontos (não o `KeyError`):
    /// este arquivo é núcleo e não importa a folha `backup_arca`. A tela decide pelo `code`.
    #[error("{message}")]
    BackupKey { code: &'static str, message: String },
    /// P44 — falha dos comandos de backup/restauração cifrados (exceto a chave, que usa `BackupKey`).
    /// Mesmo formato de código e texto fixos: o núcleo não importa a folha `backup_arca`.
    #[error("{message}")]
    Backup { code: &'static str, message: String },
}

impl AppError {
    fn code(&self) -> &'static str {
        match self {
            AppError::InvalidGuard(_) => "INVALID_GUARD",
            AppError::EqualThresholds => "EQUAL_THRESHOLDS",
            AppError::UnknownIndicator(_) => "UNKNOWN_INDICATOR",
            AppError::NotFound(_) => "NOT_FOUND",
            AppError::CollectorBusy => "COLLECTOR_BUSY",
            AppError::InvalidInput(_) => "INVALID_INPUT",
            AppError::RestoreBusy => "RESTORE_BUSY",
            AppError::RestoreIncomplete(_) => "RESTORE_INCOMPLETE",
            AppError::Database(_) => "DATABASE_ERROR",
            AppError::Keyring(_) => "KEYRING_ERROR",
            AppError::Http(_) => "HTTP_ERROR",
            AppError::TruthIdNotFound => "TRUTHID_NOT_FOUND",
            AppError::TruthId(_) => "TRUTHID_ERROR",
            AppError::InvalidAddress(_) => "INVALID_ADDRESS",
            AppError::Rpc(_) => "RPC_ERROR",
            AppError::Io(_) => "IO_ERROR",
            AppError::Arweave(_) => "ARWEAVE_ERROR",
            AppError::Decryption(_) => "DECRYPTION_ERROR",
            AppError::Json(_) => "JSON_ERROR",
            AppError::CryptoSource(_) => "CRYPTO_SOURCE_ERROR",
            AppError::NoData(_) => "NO_DATA",
            AppError::ProviderUnavailable(_) => "PROVIDER_UNAVAILABLE",
            AppError::UpdateRejected(_) => "UPDATE_REJECTED",
            AppError::Device(_) => "DEVICE_ERROR",
            AppError::ModuleDisabled(_) => "MODULE_DISABLED",
            AppError::BackupKey { code, .. } => *code,
            AppError::Backup { .. } => "BACKUP_STORE",
        }
    }
}

// Tauri serializes command errors to the frontend as JSON, so this shapes
// them as `{ code, message }` instead of a bare string the UI can't switch on.
impl Serialize for AppError {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeStruct;
        let mut state = serializer.serialize_struct("AppError", 2)?;
        state.serialize_field("code", self.code())?;
        state.serialize_field("message", &self.to_string())?;
        state.end()
    }
}
