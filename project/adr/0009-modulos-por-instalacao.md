# 0009: A pessoa escolhe quais módulos usa, por instalação, ativados em tempo de execução

**Data:** 2026-12-09

## Contexto
O ADR 0007 descartou "módulos instaláveis ou plugins" com a razão "um usuário e um banco". Essa premissa muda: o dono quer vender **serviços** em cima do anchor (sync/backup, alertas fora do app, dados), com o app grátis e aberto (MIT), e quer que quem usa escolha o que quer ter. Conta e cobrança ficam no Arven; o anchor continua só produto.

Fatos medidos em 2026-12-09 (leitura, `desktop/src-tauri`):
- Não há `[features]` no `Cargo.toml` e há um único `generate_handler!` com ~260 comandos (`lib.rs:71-333`).
- As migrations são uma sequência única; `alert_rule` tem FK para `valuation` (alertas dependem de teses). Teses, carteira e alertas não podem ficar sem as tabelas.
- Só `sync_backup` e `wallet_viewer` têm dependências pesadas exclusivas.
- O opt-in do wallet viewer já existe e é **global** (`wallet_viewer/store.rs`, uma linha, sem `workspace_id`), vem desligado, e a aba só aparece com ele ligado (`App.tsx`).
- O onboarding roda antes de haver um workspace **selecionado** (`App.tsx`: sem `workspaceId`, a tela é o `WorkspaceGate`). Já existe um workspace no banco ("Meu Workspace", inserido por `m20260729_090000` em todo banco), por isso a carga não usa a existência de workspace como sinal.

## Decisão
1. **Escolha por instalação, ativada em tempo de execução.** Um binário só. Uma tabela global `app_modules` (`module`, `enabled`, `updated_at`) com uma linha por módulo opcional e disponível. O módulo desligado some da interface, recusa comandos e para suas tarefas de fundo; **desligar não apaga dado**.
2. **Catálogo como dado** em `src/modules.rs` (raiz do crate, neutro, como `workspace_currency.rs`): id, se é núcleo, se está disponível, o padrão sem linha e as dependências.
   - Núcleo, sempre ligado: `teses`, `carteira`.
   - Opcionais: `financas` (requer carteira), `importacao` (requer carteira e finanças), `alertas` (requer teses), `wallet_viewer`.
   - `sync`: no catálogo como "em breve" (indisponível), entra como serviço pago em outro plano.
3. **Sem linha = valor padrão do catálogo** (ligado, exceto `wallet_viewer`, que continua desligado). **Nenhuma linha na tabela = instalação nova**: o app mostra o onboarding. Quem já usava o app antes dos módulos recebe "tudo ligado" (o wallet viewer mantém o estado que tinha) e não vê o onboarding. **Quem faz essa carga é o `db::migrate`, não a migration:** a migration não distingue instalação nova de antiga, porque uma migration anterior (`m20260729_090000`) insere um "Meu Workspace" em todo banco (achado pelos testes, 2026-12-09). O sinal é a tabela `workspace` já existir e a `app_modules` ainda não, no instante em que o app abre.
4. **As linhas entram todas juntas** (onboarding e a primeira mudança em Configurações escrevem o conjunto inteiro, numa transação), nunca uma linha solta.
5. **Ligar um módulo liga as dependências; desligar um módulo de que outro depende é recusado**, dizendo qual.
6. A guarda no backend (erro próprio, como `store::require_enabled` do wallet viewer) é o que desliga de verdade; esconder a aba é só a cara. Isso é a etapa 2 do plano.
7. **Este ADR substitui, em parte, a linha do ADR 0007** "Módulos instaláveis ou plugins: descartada". Continuam descartados: dividir em vários crates e mover arquivos por domínio sem vigia.

## Alternativas
- **Escolha por workspace:** descartada pelo dono em 2026-12-09. O onboarding vem antes de existir workspace, o opt-in do wallet viewer já é global, e "qual parte do app instalar" é uma escolha da instalação.
- **Cargo features só para sync e wallet (edição enxuta):** adiada. Ganho pequeno agora (binário menor e menos superfície) contra `#[cfg]` em ~44 comandos e ajuste dos testes de backup. Reavaliar quando houver pedido real de uma edição sem sync.
- **Cargo features em todos os domínios:** descartada. `#[cfg]` em ~260 comandos e ~30 `mod`, `flow_tests.rs` de 7.577 linhas importa de quase todos os domínios, e as tabelas de teses, carteira e alertas existem de qualquer jeito.
- **Plugins baixáveis:** descartada. Carregar código depois da instalação mexe com assinatura, updater e superfície de ataque (§4), sem necessidade hoje.
- **Importação parcial sem Finanças:** descartada pelo dono. Marcar Importação liga Finanças e Carteira.

## Consequências
- Quem usa escolhe o que vê; o binário e o banco continuam com tudo. "Desligado" quer dizer invisível e inerte, não ausente do disco.
- Migration nova (§4): `app_modules`, reversível (`down` apaga a tabela). O `flow_tests.rs` não muda: banco novo não tem linha, e sem linha vale o padrão.
- **Limites conhecidos do sinal "já usava"** (achados pelo `security-auditor` em 2026-12-09; nenhum perde dado nem liga módulo indisponível):
  - Um banco que chegou à migration dos módulos por outro caminho (copiar um `anchor.db` antigo por cima do atual) conta como "já usava" e recebe tudo ligado, sem onboarding. Benigno: a pessoa muda em Configurações → Módulos. (O restore de snapshot, `import_snapshot`, exige `schema_version` idêntica e não cai neste caso; ver "Backup e sync" abaixo.)
  - Um **primeiro start de banco novo interrompido** no meio das migrations (depois da `m20260729`, que cria o "Meu Workspace") também conta como "já usava": pula o onboarding e fica com o padrão. Benigno.
  - **Janela entre criar a tabela e a carga** (`db::migrate` roda a migration e depois a carga, em duas operações, sem atomicidade): se o processo morrer ou a carga falhar nessa janela, o app não abre naquele start; no seguinte `app_modules` já existe e está vazia, e a pessoa vê o onboarding de instalação nova. Recuperável (ela refaz a escolha), mas o wallet viewer que estava ligado volta **desligado**, sem aviso. Não foi fechado: uma carga atômica dentro da migration exigiria adivinhar "instalação antiga" por heurística de relógio (`seaql_migrations.applied_at`), pior que o limite. A carga já não depende de `wallet_viewer_settings` existir (ausente = desligado), para uma migration futura não impedir o app de abrir.
  - **Não verificado:** se cada migration roda em transação própria no SQLite com a versão do `sea-orm-migration` do `Cargo.lock` (o auditor não achou o código-fonte no registro local).
- **Backup e sync (aberto, decisão do dono):** `import_snapshot` (`backup.rs:239-255`) apaga e reinsere toda tabela do snapshot, inclusive `app_modules`. Logo a escolha de módulos **viaja com o backup**: um restore troca a escolha da instalação local, e um backup feito com a tabela vazia traz o onboarding de volta. Isso contradiz o texto "por instalação" se a ideia for a escolha ficar no aparelho. Sem decisão, o comportamento é o do código (a escolha vai no backup). O mesmo vale para `wallet_viewer_settings` até a etapa 2.
- **A garantia mora na escrita, não na leitura:** `write_all` só grava conjuntos fechados sob as dependências, e `effective` não reconfere `requires`. Uma linha editada à mão (ou vinda de um snapshot de outra versão do catálogo) pode deixar um módulo ligado sem o requisito. As guardas da etapa 2 confiam nas linhas escritas por `write_all`. Um teste de invariante (`the_catalog_is_closed_under_requirements`) segura o catálogo, para a escrita nunca gerar um conjunto aberto.
- **Concorrência:** `set_enabled` lê o estado fora da transação de `write_all`; duas chamadas simultâneas podem perder o toggle de uma (o estado final é sempre um conjunto fechado). Com um usuário e uma tela, aceito. A atomicidade da transação de `write_all` (falha no meio devolve o estado anterior) **não tem teste**; é comportamento do `sea-orm`, não provado aqui.
- `set_enabled` numa instalação nova grava o conjunto inteiro e encerra o onboarding sem a pessoa ver. O front só abre Configurações depois do onboarding (etapa 4), então não é alcançável pela interface.
- **E2E:** os specs abrem um banco novo por execução (`ANCHOR_DB_PATH`); com o onboarding, cada um cai na tela de escolha. A etapa 4 trata isso (o onboarding precisa de um jeito de ser completado ou pulado nos specs).
- O wallet viewer passa a ler o estado de `app_modules` na etapa 2; a tabela antiga `wallet_viewer_settings` fica como está (sem `DROP`), só deixa de ser a fonte.
- Serviços pagos (sync, alertas no servidor) seguem outra regra: **falha fechada**, sem prova de direito de uso o serviço fica desligado. Essa regra é do plano deles, não deste ADR.
- O vigia (`boundary_tests.rs`) é textual e não pega `use super::*` nem re-export; a checagem de que todo comando opcional chama a guarda é rede de proteção, não fronteira de segurança.
- **Custo de reverter:** baixo (remover a tabela, a guarda e o filtro do front); o dado do usuário não muda.
- **Não verificado:** o acoplamento entre as pastas do front; onde o `pending` mistura domínios (`count_pending`).
