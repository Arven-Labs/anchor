// Domínio `carteira` (ADR 0007, passo 5), em fatias: aqui só o que já foi movido (fatia 1, opções;
// fatia 2, proventos e sugestão de dividendos; fatia 3, fundos, offshore, previdência e imóveis; fatia 4a, as folhas: ativos, custódia, carteiras, rentabilidade, listas, calendário e TWR; fatia 4b, os hubs: lançamentos, câmbio, custo médio, conversão de moeda, preço de posição e livro de lançamentos; fatia 5, o imposto: `commands/tax` e `domain/tax/`). A carteira não depende das finanças nem da importação
// (regra imposta por `boundary_tests.rs`). As entidades ficam em `entity/`, porque aquela pasta é
// gerada pelo `sea-orm-cli`. `commands/` e `domain/` repetem a divisão do crate porque
// `option_position`, `proventos`, `dividend_suggestion` e `tax` existem nas duas.

pub mod commands;
pub mod domain;
