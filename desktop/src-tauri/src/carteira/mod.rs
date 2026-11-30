// Domínio `carteira` (ADR 0007, passo 5), em fatias: aqui só o que já foi movido (fatia 1, opções).
// A carteira não depende das finanças nem da importação (regra imposta por `boundary_tests.rs`). As
// entidades ficam em `entity/`, porque aquela pasta é gerada pelo `sea-orm-cli`. `commands/` e
// `domain/` repetem a divisão do crate porque `option_position` (e, nas próximas fatias, `tax`,
// `proventos` e `dividend_suggestion`) existem nas duas.

pub mod commands;
pub mod domain;
