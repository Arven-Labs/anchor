// MEDICAO DO FILTRO DO CROSS (a), NAO MESCLAR: este comentario esta FORA do conjunto do `cross`.
// Domínio `financas` (ADR 0007, passo 5): contas, lançamentos gerais, dívidas, empréstimos e
// patrimônio líquido (ADR 0005). Pode depender da carteira (`net_worth` lê `commands::tax`); a
// carteira não depende daqui (regra imposta por `boundary_tests.rs`). As entidades ficam em
// `entity/`, porque aquela pasta é gerada pelo `sea-orm-cli`. `commands/` e `domain/` repetem a
// divisão do crate porque `liability`, `loan` e `net_worth` existem nas duas.

pub mod commands;
pub mod domain;
