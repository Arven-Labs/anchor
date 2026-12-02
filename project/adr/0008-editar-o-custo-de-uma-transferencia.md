# 0008: Editar o custo de uma transferência: as pernas não se editam, o conjunto de custos se substitui

**Data:** 2026-12-01

## Contexto
A Fase 19 fixou "a transferência não se edita (exclui e recria)" (`PHASE.md`, 6ª entrega; teste `invalid_transfers_are_rejected_and_a_transfer_cannot_be_edited`), e `update_general_transaction_in` recusa toda linha com `transfer_id`. Depois vieram os custos da transferência (ROADMAP, fatias 1 a 6): IOF e tarifa digitados no diálogo. Quem esquece o IOF, ou digita o valor errado, só corrige apagando a transferência inteira e refazendo-a.

Fatos lidos no código em 2026-12-01:
- Uma transferência são **duas pernas** (`transferencia_saida`, `transferencia_entrada`) ligadas por `transfer_id` (= id da perna de saída). Cada custo é uma linha `despesa` à parte, na conta de origem, com o mesmo `transfer_id`, categoria Taxes (IOF) ou Fees (tarifa), data da perna de saída (`create_transfer_in`).
- O **tipo do custo não é gravado**: só a categoria, achada por **nome** (`ensure_taxes_category`, `ensure_fees_category`). O usuário pode renomear ou apagar a categoria sem trava.
- Nenhuma outra tabela referencia uma linha de custo de transferência (`liability_installment`, `tax_payments`, `loan` e `loan_repayment` referenciam `general_transactions.id`, mas de linhas que não nascem do `create_transfer`).
- No desktop as linhas de custo não aparecem na lista: a linha "Transfer" mostra a soma ("+ X costs").

## Decisão
- A regra da Fase 19 **continua valendo para as pernas**: valor, contas, data e referência de câmbio não se editam (apague e refaça). `update_general_transaction` segue recusando linhas com `transfer_id`.
- Comando novo **`update_transfer_costs`**: recebe `workspace_id`, `transfer_id` e a lista inteira de custos (o mesmo `TransferCost` do `create_transfer`) e **substitui** o conjunto de custos da transferência, numa transação só. Lista vazia remove todos.
- As linhas novas seguem o criar: conta de origem, data da perna de saída, categoria Taxes ou Fees. O saldo da origem muda pela diferença; não há trava de saldo negativo (o criar também não tem).
- **Recusa em vez de adivinhar:** se alguma linha de custo existente não está na categoria Taxes ou Fees do workspace (renomeada, apagada ou sem categoria), o comando recusa e a tela explica ("apague a transferência e crie de novo"). Substituir apagaria sem saber o que era cada linha.
- A transferência é identificada pelo `transfer_id` **e** pelo `workspace_id`; um id que não é de perna de saída ou de outro workspace é "não encontrado".
- Só o desktop nesta fatia; o mobile (que grava direto no SQLite) entra em PR à parte, com o mesmo contrato.

## Alternativas
- **Editar linha a linha** (um comando por custo): a tela esconde as linhas de custo, então exigiria listá-las, identificá-las e tratar o caso de dois IOF na mesma transferência. Mais código para o mesmo resultado. Descartada.
- **Só mudar o valor de custos existentes:** não resolve "esqueci o IOF" nem "lancei tarifa que não existe". Descartada pelo dono.
- **Afrouxar `update_general_transaction` para aceitar linhas de custo:** o comando passaria a ter de distinguir custo de perna e a trava provada pelo teste da Fase 19 enfraqueceria. Descartada.
- **Gravar o tipo do custo (coluna `cost_kind`):** resolveria a fragilidade da categoria renomeada, mas é migration por um caso de borda. Fica como saída se a recusa incomodar na prática.
- **Permitir editar as pernas também:** mexe no saldo de duas contas em moedas diferentes e no spread gravado; fora do pedido.

## Consequências
- Corrigir um custo deixa de exigir apagar a transferência. As pernas e a referência de câmbio não mudam.
- As linhas de custo são apagadas e recriadas: os `id` e o `created_at` delas mudam. É seguro porque nada as referencia (lido acima).
- Dinheiro: muda o saldo da origem, o gasto de Taxes e Fees no mês e o patrimônio. O comando é atômico: erro no meio não altera nada.
- Transferência com custo em categoria renomeada fica sem edição até apagar e refazer; a tela diz isso.
- **Custo de reverter:** baixo. Sem migration; remover o comando e o botão basta, e os dados continuam no formato de antes.
- **Não verificado:** o app real com banco real (só o CI exerce o comando); o caso da categoria renomeada numa base de uso.

## Atualização (2026-12-02, Sessão 429)
- **Mobile entregue (PR #383):** `GeneralFinanceRepository.updateTransferCosts`, mesmo contrato (substitui o conjunto, lista vazia remove todos, pernas intactas, `transferNotFound` para id que não é perna de saída), mais o lápis na perna de saída e um diálogo mínimo. Diferenças do desktop: não há `workspace_id`; o custo não leva `notes`; a checagem das categorias **só busca**, nunca cria.
- **Reconhecimento da categoria mudou nos dois (PR #381 no desktop, #383 no mobile):** a decisão acima diz "categoria Taxes ou Fees do workspace" e a Contexto cita `ensure_*`. Agora a recusa compara com **todos** os ids de categoria chamados "Taxes" ou "Fees" (não há unique no nome), sem criar nenhuma: uma "Taxes" apagada não renasce vazia por uma edição que só mexe na tarifa. O `insert_costs` continua criando só a categoria do tipo que de fato entra, e com duas "Taxes" ele cai numa só delas (`.one()` sem `ORDER BY`, ver P24).
- **A saída oferecida no texto de recusa passou a ser dita por causa:** categoria **renomeada** se resolve renomeando de volta para Taxes ou Fees; categoria **apagada** deixa o custo sem categoria reconhecida (no mobile `deleteCategory` põe `category_id` nulo; no desktop `delete_general_transaction_category` só apaga a categoria com `delete_by_id`, e o `category_id` da despesa fica apontando para um id que não existe mais) e só apagar a transferência e criar de novo resolve.
- **"Nada referencia as linhas de custo":** conferido para o mobile **por leitura** dos `insert` do repositório (só `createTransfer` grava `transfer_id`; as tabelas que apontam para `general_transactions.id` usam tipos próprios), com `PRAGMA foreign_keys` desligado; não é prova por teste.
- **Não verificado (mobile):** o app real com banco real; o rollback do sqflite quando algo falha no meio da escrita (os testes provam só que as recusas, que acontecem antes de qualquer escrita, não mudam nada); `on Object` no `_editCosts`; lacunas P25 e P26 do `PENDING.md`.

## Atualização (2026-12-02, Sessão 430)
- **Nome de categoria único por workspace (desktop, PR #397, P24):** criar ou renomear para um nome que outra categoria do workspace já usa passa a ser recusado (comparação exata). Isso fecha o caso em que duas "Taxes" faziam o custo novo cair numa só delas, sem ordem definida; `ensure_category` também passou a ordenar por id (a de menor id vence nas duplicatas que já existem). A recusa por "categoria desconhecida" desta decisão continua a mesma. O **mobile** ganhou a mesma validação no P27 (PR #402, aguardando merge): `insertCategory` e `updateCategory` recusam com `categoryNameTaken`, o renomear só checa quando o nome muda, e a tela mostra a recusa; o `ORDER BY id` do `_ensureCategory` mobile não tem prova hoje (a tabela não tem índice em `nome`, então o SQLite já devolve a menor id). Apagar uma categoria com lançamentos deixava `category_id` órfão no desktop (P29), e por isso a mensagem de nome repetido não sugere apagá-la; o P29 (PR #413, aguardando merge) passou a soltar os lançamentos (`category_id` nulo, numa transação) e a avisar a contagem na tela, mas a mensagem continua sem sugerir apagar (apagar perde a classificação e, em Taxes ou Fees, desabilita a edição dos custos de transferência, ver P32).
