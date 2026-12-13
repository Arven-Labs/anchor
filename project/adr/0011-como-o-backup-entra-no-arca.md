# 0011: Como o banco e os anexos do anchor entram no arca (proposta)

**Data:** 2026-12-13. **Status:** **opção A aprovada pelo dono em 2026-12-13**, com duas correções (planejamento da Fase 5, mesma data): a raiz do `vault` é `app_data_dir` e a **versão vai no nome da cópia do banco** (`anchor-backup-v1/anchor.db`), não como prefixo dos anexos (o prefixo `v1/` das decisões 1 e 3 abaixo não existe com essa raiz: o caminho no manifest é relativo à raiz, `scan.rs:40-41`); o item 5 (nome do anexo em disco) entrou no PR #827. Resto do backup: nenhum código ainda. Responde as perguntas (a) e (e) do ADR 0010 ("Consequências"). Só leitura: nada abaixo foi rodado. Revisada depois da leitura do agente `arquiteto` (ver "Revisão").

## Contexto
O ADR 0010 fixa o backup cifrado sobre o arca. Antes da Fase 5 do arca (anchor como 2º consumidor) falta saber como o SQLite e os anexos viram entradas do arca. Lido em `Arven-Labs/arca`, `origin/main` (`b9e599c`), em 2026-12-13, e no anchor em `8e43c24`:
- **O motor opera sobre pastas.** `Roots { vault, config, secret }`, **uma** pasta opcional por classe (`engine.rs:77-81`). O banco precisa existir como arquivo dentro de uma pasta de classe.
- **`Class = Vault | Config | Secret`**; a ordem faz parte do formato (`manifest.rs:87-95`). Variante nova muda o formato.
- **O scan PULA arquivo, não aborta** (`scan.rs:149-195`): vão para `skipped` (motivo é `&'static str`, `scan.rs:61-66`) o arquivo acima de `MAX_FILE_BYTES` (256 MiB, `scan.rs:16`), o nome não UTF-8, o reservado, o que um filtro de `Engine::with_scan_filter` recusa ("not accepted by this device", `scan.rs:171`, `engine.rs:541`) e o caminho que `validate_path` recusa (`manifest.rs`, `check_path`: NFC, caracteres proibidos `: ? * " < > |` e de controle, caracteres de formatação, 255 **bytes** por componente). Erro de I/O ao abrir ou listar uma PASTA aborta (`scan.rs:136-141`), o que falha fechado.
- **`ClassEmptied` não barra o 1º backup** (pergunta (e)): `check_floor` só recusa com `had > 0` na ponta anterior (`engine.rs:1240-1256`). Sem ponta anterior, `had` é 0. Lido, não rodado.
- **Anchor:** banco aberto com `sqlite://...?mode=rwc` (`db.rs:77`); em release `anchor.db`, `-wal` e `-shm` ficam na pasta base dos anexos (`storage/mod.rs:21-25`). O nome gravado do anexo é `{ts}_{hex8}_{nome original}` e o `sanitize_file_name` só troca `/` e `\` (`carteira/commands/property.rs:134-140`, `:22-24`). O nome original também está no banco (`original_file_name`, `property.rs:145`). Não li o equivalente em `thesis.rs`.
- **`restore` do arca exige raiz que não exista ou esteja vazia** (`TargetNotEmpty`, `engine.rs:2594`).

## Decisão proposta (opção A)
1. **Raiz do `vault` = `app_data_dir`**, com `Engine::with_scan_filter` aceitando só `asset_attachments/`, `thesis_attachments/` e a cópia preparada do banco. O banco vivo (`anchor.db`, `-wal`, `-shm`) e o resto da pasta ficam de fora. Preço: eles entram em `skipped` a cada backup ("not accepted by this device"). A alternativa (pasta de preparo com cópia dos anexos) dobra disco e I/O a cada backup; descartada.
2. **Banco:** cópia consistente numa subpasta de preparo dentro dessa raiz, por `VACUUM INTO '<arquivo>'` (ou a API de backup do SQLite). **Não testado** com o app aberto nem com WAL ativo, nem o que o `VACUUM INTO` faz pelo sea-orm com o pool aberto.
3. **Layout versionado (corrigido em 2026-12-13: a versão vai no nome da cópia, `anchor-backup-v1/anchor.db`; os anexos saem como `asset_attachments/...`, sem prefixo, porque a raiz é `app_data_dir`):** ~~caminhos com prefixo de versão (`v1/anchor.db`, `v1/asset_attachments/...`)~~. O layout fica gravado no histórico de cada assinante e o S3 não apaga (ADR 0010; sem GC no arca); mudança futura vira prefixo novo, não migração.
4. **Classe:** tudo em `vault`, sem variante nova. A cópia `.conflito-*` é inofensiva com um dispositivo só, mas "um dispositivo só" não é garantido pelo produto (PC novo restaurado com o antigo ainda fazendo backup): a etapa 0 da Fase 5 lê o que o `snapshot` faz com duas pontas (não lido).
5. **Nome em disco dos anexos novos:** `{ts}_{hex8}` mais uma extensão ASCII; o nome original já está no banco. Isso elimina para anexos novos a classe inteira de recusa (NFC, caracteres proibidos, 255 bytes, bidi) e o nome do documento no `Debug` da classe `vault` (que não é redigido, `manifest.rs:105-111`). Anexos antigos: migração ou limite escrito. **Muda comportamento do anchor (é decisão do dono).**
6. **O que o backup recusa em vez de avisar:** cópia do banco em `skipped` ou ausente dos candidatos é **erro** que recusa o backup (uma cópia acima de 256 MiB some do manifest e o restore devolveria anexos sem banco). Anexo em `skipped` é aviso visível ("N anexos fora do backup, motivo"); o anchor monta o aviso só com o que está dentro das pastas de anexo, sem comparar o texto dos motivos do filtro. Motivo tipado no arca, se preciso, é item do arca.
7. **Restore:** código novo, para uma pasta vazia (por `TargetNotEmpty`), e depois o anchor move os arquivos para o lugar; restaurar direto em `app_data_dir` é impossível. **Com o app fechado ou o pool fechado, e apagando `-wal` e `-shm` antigos antes de pôr o `anchor.db` novo** (WAL velho aplicado a arquivo novo pode corromper; da doc do SQLite, de memória, confiança média-alta, não verificado). O restore atual roda com o app aberto, numa transação (`backup.rs:344-349`, recusa `schema_version` diferente): isto muda a experiência. Herda os limites do P43 (`RESTORE_INCOMPLETE`, `backup.rs:405-418`).

## Alternativas
| Opção | O que é | Custo de reverter | Acoplamento |
|---|---|---|---|
| **A** (proposta) | raiz `app_data_dir` + filtro, `VACUUM INTO`, tudo em `vault` | Baixo **só antes do 1º backup real**; depois o layout fica no histórico (mitigado pelo prefixo `v1/`) | Anchor depende das regras de caminho do arca, do teto de 256 MiB, do filtro (ponteiro de função sem captura), do `TargetNotEmpty` e das versões de tokio/reqwest/rustls (ADR 0010, não verificado) |
| B | Variante de classe nova no arca (`Database`) | **Alto**: muda o formato do manifest do arca | O arca passa a conhecer SQLite |
| C | Empacotar banco e anexos num arquivo único | Médio | Um pacote acima de 256 MiB é **pulado inteiro**; e o reuso por hash só vale com arquivo idêntico à ponta (`engine.rs:1281-1285`), então cada backup reenviaria tudo |

Nota de custo: em A o banco também sobe inteiro a cada backup (um byte muda o arquivo todo) e fica guardado sem GC. A deduplicação só ajuda os anexos. Custo = tamanho do banco × número de backups: ligar à pergunta (b) do ADR 0010, ainda sem medida.

## Limites e riscos (todos "não verificado")
- `VACUUM INTO` com app aberto e WAL ativo; se o sqlx-sqlite liga WAL por padrão (o comentário de `storage/mod.rs:21` sugere que sim); o que mais mora em `app_data_dir`; `thesis.rs`.
- Quantos anexos reais caem em NFC, caracteres proibidos ou 255 bytes (macOS costuma gravar NFD, confiança média); o dono ainda não usa o app.
- Tamanho do Workspace: estimado, não medido (P44).

## Consequências
- Habilita o passo 3 do P44. A etapa 0 do plano dele roda o que está "não verificado" acima.
- §4 do AGENTS.md (cripto, infraestrutura): o `security-auditor` lê o plano da Fase 5 antes do 1º teste.
- Se o dono escolher B, a decisão é do arca (ADR lá), não deste repo.

## Revisão
O `arquiteto` leu a 1ª versão (2026-12-13): confirmou as afirmações de `engine.rs`, `scan.rs`, `manifest.rs`, `db.rs` e `backup.rs`. Achados aplicados: raiz do `vault` indefinida (item 1), `skipped` ruidoso (item 6), banco pulado vira erro (item 6), nome do anexo (item 5), `-wal`/`-shm` no restore (item 7), prefixo de versão (item 3), motivo fraco contra C, `Debug` do `vault`, "um dispositivo só" (item 4), SHA e linhas. Conferi eu mesmo `sanitize_file_name` (`property.rs:22-24`) e `with_scan_filter` (`engine.rs:541`); o resto fica "lido pelo arquiteto".
