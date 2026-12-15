# 0012: VaultKey do backup cifrado (proposta)

**Data:** 2026-12-14. **Status:** decidido pelo dono em 2026-12-14 (Sessão 481): chave nova só do anchor (A1) com separação de domínio por HKDF no anchor (A1b). Lido pelo `security-auditor` e pelo `arquiteto` (seção "Leitura dos agentes"). Resolve P44 (f). **O `adopt` (P44 (j)) saiu deste ADR**: vai para o plano do PR que troca o `anchor.db` vivo (ver "Fora deste ADR").

## Contexto
O ADR 0010 fixa o backup cifrado sobre o arca e o 0011 diz como o banco e os anexos entram nele. O módulo `backup_arca` (#839 e #861) recebe a `VaultKey` por parâmetro e **não tem chamador de produção**: ninguém decidiu de onde a chave vem. Lido no arca, rev `c2f5032` (o que o anchor fixa, `desktop/src-tauri/Cargo.toml:54`; `crypto.rs` e `recovery.rs` são iguais em `origin/main`), e no anchor:

- **A frase é a chave.** As 24 palavras BIP-39 **são** a `vault_key` de 256 bits, sem PBKDF2 nem derivação (`arca-core/src/recovery.rs:1-2`). `VaultKey::from_phrase` termina em `VaultKey::from_bytes` (`recovery.rs:72-103`).
- **As subchaves não levam o consumidor.** HKDF-SHA256 com `salt = "arca"` e `info = "arca/v1/<tipo>/<época>"` (`crypto.rs:25`, `:115-123`). Duas apps com a mesma `VaultKey` têm as mesmas subchaves: quem tem a chave em outro contexto sela um manifest que o anchor aceita (docstring de `backup_arca/mod.rs:587-591`). Daí o P44 (f).
- **As frases de dois produtos são indistinguíveis**: 256 bits crus, sem marca de produto. Quem digita a frase do Warden no anchor entrega ao anchor a chave do Warden.
- **`VaultKey::generate()`** devolve 32 bytes do sistema operacional (`crypto.rs:38-44`, via `getrandom`) e `Result` (`Error::Random`).
- **O anchor depende de `keyring = "4"`** (`Cargo.toml:26`; o lock resolve `4.1.4`). O único uso hoje, `from_keyring`, transforma **qualquer** erro em `None` (`finance_core/api_keys.rs:101-103`). A API separa `NoEntry` de `NoStorageAccess`, `PlatformFailure` e `NoDefaultStore` (`keyring-core-1.0.0/src/error.rs:30-40`, lido pelo auditor). No `keyring` 4.1.4, `Entry::new` liga a flag antes de inicializar o store (`v1.rs:48-52`): se a 1ª chamada do processo falhar, as seguintes dão `NoDefaultStore` até reiniciar.
- **O anchor fixa a época 0** (`backup_arca/mod.rs:334`); não há fluxo de rotação no app.

## Decisão
1. **Chave-raiz `K`: 32 bytes aleatórios gerados só para o anchor** (`VaultKey::generate()`), nunca derivados nem reaproveitados de outro produto.
2. **Separação de domínio no anchor:** a `VaultKey` que o anchor entrega ao arca é `VaultKey::from_bytes(HKDF-SHA256(K, info = "anchor/backup/v1"))` (RFC 5869 §3.2). Uma frase do Warden digitada no anchor vira outra `K` e dá outra chave, então não abre nem sela nada do outro produto. **Não muda o arca.** `hkdf = "0.12"` **já é dependência direta do anchor** (`desktop/src-tauri/Cargo.toml:52`; usada em `ipns_key.rs`, `pin_content_cipher.rs` e `sync_snapshot_cipher.rs`): nenhuma avaliação nova (corrigido na Sessão 483; a versão anterior desta frase dizia "a introduzir"). Só `zeroize = "1"` entra como dependência direta nova (aprovada pelo dono em 2026-12-14; já estava no `Cargo.lock` via `arca-core`). **Esta decisão ajusta o ADR 0010 (item 1, "a cifra, as chaves e o formato são do arca"):** o HKDF de domínio que fixa a chave do backup é do anchor.
3. **A frase de 24 palavras codifica `K`**, pelo codec do arca (`recovery.rs`). Ela é a única cópia fora do dispositivo, e o texto da tela não a chama de "a chave do arca".
4. **Ordem obrigatória:** gerar `K` em memória, mostrar a frase, a pessoa confirmá-la, **só então** gravar `K` no keyring. Assim, "`K` no keyring" implica "frase confirmada", e o 1º backup nunca cifra com uma chave que só existe no keyring. **Limite (Sessão 484, `key_flow.rs`):** a "confirmação" são 3 palavras sorteadas que o backend pede, e quem chama `begin_backup_key` recebe a frase e as posições na mesma resposta; ela prova que a tela perguntou, não que a pessoa guardou a frase. O `Pending` (frase e `K`) fica na memória até `confirm`, `cancel`, outro `begin`, `restore` ok ou o app fechar, sem prazo nem teto de tentativas (o oráculo de 3 palavras custa ~2048³ chamadas e acertar só grava a chave que a própria sessão gerou).
5. **Keyring:** guardar `K` com `set_secret(&[u8])` e ler com `get_secret()`, o `Vec` devolvido em `Zeroizing` logo em seguida (nada de `set_password` com hex ou base64: cria `String` que não se apaga; e `get_password` sobre segredo binário põe os bytes em `keyring::Error::BadEncoding`, que o `AppError` imprime com `Debug`). A frase **nunca** vai para o keyring.
6. **Quando gerar chave nova:** só com `keyring::Error::NoEntry` **e** sem o arquivo de estado do arca (`anchor-backup-state/`, `mod.rs:119-121`) **e** sem manifest na loja. Qualquer outro erro do keyring para o fluxo e diz que não conseguiu ler o chaveiro. **Nunca** sobrescrever uma entrada existente. Com o estado presente e a chave ausente, a pessoa digita a frase, não configura do zero. **Estreitado na Sessão 484 (decisão do dono, 2026-12-15):** `restore_backup_key` só grava a frase digitada quando a pasta escolhida tem manifest e a frase o abre; pasta sem manifest é `NoBackupsToCheck`, mesmo com estado local (antes a frase era aceita sem conferência, e uma frase de outro produto ficaria presa: a entrada nunca se sobrescreve e não há "esquecer a chave"). Custo: um PC novo cuja pasta ainda não sincronizou não digita a frase até ela ter backups; quem perdeu a pasta de vez não recupera pela frase.
7. **Texto da tela** (aviso de perda da frase, redação dos erros): decisão do dono no PR da tela.

## Alternativas
| Opção | O que é | Por que não |
|---|---|---|
| A2 | Derivar da frase do Warden | Acopla o anchor ao Warden; quem não o usa fica sem saída; a rotação do Warden gera `VaultKey` nova (ADR 0018 do arca, item 6(3)) e quebraria os backups do anchor. Custo de reverter: difícil. |
| A3 | O arca põe o consumidor no `info` do HKDF | **Não muda o formato** (o rótulo só existe no `info`; o cabeçalho de 36 bytes não leva consumidor, `crypto.rs:195-200`) e pode ser aditivo. Descartada porque só tem valor se a mesma chave for compartilhada, e compartilhar acopla o ciclo de vida e o raio de dano: um dispositivo do Warden comprometido abriria os backups do anchor. Custo no arca: três pontos de derivação (`EpochKeys::derive`, `next`, `discover_epoch`), os vetores e o teste de separação de domínio. Custo de reverter: médio. |
| A1 pura | `K` direto como `VaultKey`, sem HKDF no anchor | Frase do Warden colada no anchor vira a chave do backup (risco do auditor, confiança alta). |
| Aceitar a frase só se abrir um manifest do anchor | Defesa na digitação | Não protege o 1º backup (loja vazia) e não muda a derivação. |

## Consequências
- **A pessoa guarda uma 2ª frase** (a do Warden é outra). Perdê-la perde o backup (ADR 0010); o produto diz isso antes de cobrar.
- **Exclusividade por construção e por domínio**, sem mudar o arca.
- **Custo de reverter:** médio antes do 1º backup real; **difícil depois** (trocar a chave exige backup completo novo e frase nova para cada pessoa, e o app não tem rotação: a época é fixa em 0). **Vazamento da frase não tem fluxo de rotação hoje**; vira limite escrito no PENDING.
- **Limite de memória:** a frase digitada atravessa o webview como string JS e chega ao IPC numa `String` do serde que não se apaga antes do `from_phrase`; `export_bytes` mostra os bytes no `Debug`. O campo de digitação leva `autocomplete="off"`, `spellcheck="false"` e `autocorrect="off"`. É o limite que `crypto.rs:9-10` já admite.
- **Modelo de ameaça do keyring:** outro usuário do SO não lê o item; root e, em geral, um processo do mesmo usuário leem (conhecimento geral, **não verificado** por plataforma). Um malware com a chave sela uma versão com SQLite arbitrário: o banco restaurado continua entrada não confiável (`mod.rs:587-591`).
- **A exclusividade é da chave, não da loja:** o gateway isola por conta (`acct-<sha256>/`, ADR 0019 do arca), não por produto. Se o Warden usar a mesma conta no mesmo gateway, os manifests de um aparecem como ilegíveis para o outro (`BackupsUnreadable`). Item para o ADR 0019 do arca (inferido, não verificado).

## Fora deste ADR
- **`adopt` e restauração em PC novo (P44 (j)):** decidido em 2026-12-14 que vai para o plano do PR que troca o `anchor.db` vivo. As leituras dos agentes para esse plano estão no P44 do `PENDING.md`: o gatilho é a **troca concluída do banco**, não o `restore_to`; a marca não pode viver na tela; o `adopt` aceita qualquer ponta e apaga a proteção contra rollback; a opção recomendada é a B3 (`DeviceState { key_epoch: 0, last_accepted: <ponta vista no restore> }` por `DeviceState::save`, `arca-core/src/state.rs:27-31` e `:67`), com uma API de "aceitar ponta" no arca como item futuro (a trava do estado é `pub(crate)`).

## Não verificado
- Keyring em Windows, macOS e Linux sem Secret Service; se o `keyring` 4 exige configurar um store padrão antes do 1º uso.
- Que `Zeroizing<String>` desserializa pelo IPC do Tauri; o CSP e a superfície de injeção de script do webview.
- `begin_epoch` por dentro (rotação futura) e onde o Warden guarda a `VaultKey`.
- Que a pessoa-alvo aceita guardar uma frase própria do anchor (nenhuma conversa registrada, P44).
- Nenhum teste nem `cargo` foi rodado: o ADR é só documento.

## Leitura dos agentes
**`arquiteto` e `security-auditor`, 2026-12-14, só leitura.** Pontos aplicados acima: o motivo de A3 estava errado (corrigido); `from_phrase` fecha a premissa da chave reconstruída; `NoEntry` contra os outros erros do keyring; frase confirmada antes de gravar a chave; `set_secret` em `Zeroizing`; separação de domínio contra frase de outro produto (opção que o auditor propôs e o dono escolheu); `rev c2f5032` no lugar de `origin/main`. **Ficaram para o PR da troca do banco:** os achados sobre o `adopt` (gatilho, estado fora da tela, `adopt` largo demais, saídas que o módulo promete e ficariam sem caminho). **Não relido pelos agentes depois da reescrita.**
