// Domínio `importacao` (ADR 0007, passo 5): a camada de topo que cola extrato bancário e corretora
// (CSV/OFX, renda fixa, liquidação de corretora). Pode depender da carteira e das finanças; ninguém
// fora dela depende dela (regra imposta por `boundary_tests.rs`). A entidade `import_pending` fica em
// `entity/`, porque aquela pasta é gerada pelo `sea-orm-cli`.

pub mod broker_settlement_io;
pub mod fixed_income_io;
pub mod pending;
pub mod porquinho_estimate;
pub mod porquinho_yield;
pub mod portfolio_io;
pub mod statement_io;
