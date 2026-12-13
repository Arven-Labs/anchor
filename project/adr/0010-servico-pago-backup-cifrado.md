# 0010: O primeiro serviço pago é o backup cifrado no cliente, sobre o arca, e o servidor não decifra

**Data:** 2026-12-13. **Status:** decisão do dono (conversa de 2026-12-13); nenhum código escrito. Atualiza o ADR 0006 (não o revoga). Revisado depois da leitura do agente `arquiteto` (ver "Revisão").

## Contexto
O dono definiu o anchor como produto da vez, com o marco "1º usuário pagante" até 2027-12-31 (`docs/produto-da-vez.md`, repo do workspace). Respostas dele em 2026-12-13:
- Pagante: investidor brasileiro com carteira e DARF. Cobrança: **assinatura**. Canal: site próprio e release do GitHub.
- Visão: o dono opera o servidor do usuário (backup e dados na nuvem agora; depois versão web, como o warden faz com o desktop; depois integração com a B3).
- **Regra de segurança: o servidor não pode decifrar os dados.** É premissa deste ADR, não opção.

Fatos lidos em 2026-12-13:
- ADR 0006 (anchor): o anchor adotará o arca quando as fases 4 e 5 dele terminarem; Fase 8 (TruthID + Arweave) congelada; não usar `pin_database_snapshot` com banco real (destino público, sem cifra).
- `arca/project/OVERVIEW.md` linhas 16 a 21: Fase 3 (backup externo S3) **feita em 2026-11-18**; Fase 4 (revisão de segurança) **em andamento**; Fase 5 (anchor como 2º consumidor) **não iniciada**.
- `arca/project/adr/0007`: backends do arca são disco, hub e S3-compatível. `adr/0003`: formato versionado, **sem chunking**. `adr/0017:9` (lido pelo arquiteto): sem GC, e `delete` é `Unsupported` no S3.
- `arca/crates/arca-core/src/scan.rs:16`: teto de 256 MiB por arquivo; acima disso o arquivo é pulado ("file too large"). `s3.rs:29-41`: `S3Config` não tem prefixo por usuário (endpoint, região, bucket, chaves).
- `anchor/desktop/src-tauri/src/backup.rs`: o backup do anchor é um `BackupSnapshot` JSON (todas as tabelas e os anexos em base64) e **`import_snapshot` recusa restaurar se o `schema_version` do backup difere do instalado** (`backup.rs:343-351`, lido). Só o desktop tem esse código (não há equivalente em `mobile/`, lido pelo arquiteto).
- `arven/project/adr/0004` e `0007`: nenhum produto cobra; o gatilho para conta e cobrança é o dono escolher o produto. O `0008` do arven (lido pelo arquiteto no GitHub; o checkout local estava velho) diz que cada produto é dono dos próprios dados e o arven só de conta, plano e entitlement.
- `warden/project/HOSPEDAGEM.md`: desenho de um contêiner por cliente em que o operador vê tudo (linha 210, lida pelo arquiteto); partes dele já foram implementadas (orquestrador, backup, gateway). O modelo não serve para esta premissa pelo motivo "o operador vê tudo", não por não existir.

## Decisão
1. **O 1º serviço pago é o backup cifrado do Workspace** (banco e anexos). A cifra, as chaves e o formato são do **arca**; o servidor só vê bytes opacos e nomes de objeto.
2. **Unidade de backup: uma cópia consistente do SQLite mais a pasta de anexos**, como raízes do arca (o arca deduplica por arquivo, então só o que mudou sobe). **Não** o `BackupSnapshot` JSON inteiro: ele reenvia tudo a cada backup num armazenamento sem GC, passa do teto de 256 MiB com anexos grandes e não restaura depois de uma atualização do app (trava de `schema_version`). O restore troca o `.db` com o app fechado, e o app migra para a frente ao abrir (`db.rs:57`, `Migrator::up`, lido pelo arquiteto). Não verifiquei como obter a cópia consistente (`VACUUM INTO` pelo sea-orm).
3. **Credencial: um intermediário fino**, fora do Warden, serve o contrato `/arca/v1/` (`arca_core::server::handle`, sem rede nem autenticação, `server.rs:1-4`, lido pelo arquiteto) sobre o `S3Store` do operador, com token emitido a partir da conta do arven. A chave S3 nunca sai do operador, e o entitlement é checado no `PUT`. **Isto é decisão estrutural com ADR próprio e `security-auditor` antes de código** (infra e autenticação, AGENTS §4); este ADR só a fixa como direção.
4. **Fronteira entre projetos:**
   - **arca:** cifra, manifest, restauração, frase de recuperação, proteção contra rollback.
   - **arven:** conta, plano, cobrança, entitlement.
   - **anchor:** o que entra no backup, a tela de backup e restauração, o aviso de perda da frase.
5. **Atualização do ADR 0006:** a Fase 5 do arca (anchor como 2º consumidor) passa a ser a próxima entrega do anchor. **O portão antes de cobrar não é "a Fase 4 inteira"**: é o subconjunto que o anchor usa (cifra, `S3Store`/contrato HTTP, restauração) mais a revisão do que a Fase 5 acrescentar (uma classe nova ou prefixo), com testes do arca no Windows e no macOS, porque o anchor gera build para os dois (`anchor/.github/workflows/build.yml`) e o CI do arca só roda em Linux (`arca/.github/workflows/rust.yml`, lido pelo arquiteto). Que o pagante use Windows é palpite, não medido. A Fase 8 segue congelada.
6. **Versão web e B3 ficam para ADRs próprios.** Num servidor que não decifra, a web decifra no navegador, com a chave vinda da frase ou da senha; a B3 só pode ser lida por um cliente do usuário, não pelo servidor.

## O que isto permite afirmar e o que NÃO permite
- **Permite:** "o operador não consegue ler seus dados" **desde que** a cifra esteja só no cliente e o servidor nunca receba a chave ou a frase.
- **Não permite:** dizer "seguro" ou "sem risco". O operador ainda vê quando, quanto e com que frequência o usuário faz backup, e pode apagar ou reter objetos. A proteção contra rollback do arca tem limites no `arca/project/PENDING.md` P-31.
- **Perda da frase de recuperação = dados do backup perdidos.** O produto precisa dizer isso ao usuário antes de cobrar.
- **Cancelamento e pedido de exclusão (LGPD) são operação manual no armazenamento**, porque o arca não apaga (ADR 0017 do arca).

## Alternativas descartadas
- **Servidor que hospeda o app inteiro (um contêiner por cliente):** o operador veria tudo.
- **Chave S3 por assinante no dispositivo:** sem servidor nosso, mas o `S3Config` não tem prefixo (exigiria mudar o arca), o corte do assinante só acontece revogando a chave, e acopla o arven à API do provedor. O arca já descartou chave S3 no lugar de token no dispositivo (ADR 0015, `:25`, lido pelo arquiteto).
- **O hub `warden-server` como servidor:** o contrato `/arca/v1/` é separável do Warden; o que é do Warden é o pareamento e o token do `Hello` (ADR 0016), que o anchor não precisa. Por isso o intermediário da decisão 3 é preferível a acoplar o anchor ao `warden-server`.
- **URLs pré-assinadas:** exigiriam um `BlobStore` novo no arca.
- **JSON inteiro como unidade de backup:** ver decisão 2.
- **Terminar a Fase 8 (TruthID + Arweave):** código próprio de cifra sobre destino permanente e público (ADR 0006).
- **Sync por tabela e vários dispositivos no 1º serviço:** merge nosso sobre dados de dinheiro.

## Consequências
- **Ordem proposta de entrega:** (1) medir o tamanho de um Workspace real; (2) ADR do intermediário e do entitlement, **antes** de o arven fixar o formato do entitlement (P-04 e P-05 dele); (3) Fase 5 no arca com o bucket do próprio dono (dogfood, sem arven); (4) portão de segurança com Windows e macOS; (5) arven (conta, cobrança). O backup com o bucket do dono funciona sem o arven.
- **Perguntas abertas, a ler ou medir antes de código:** (a) como a cópia do SQLite e os anexos entram nas classes do arca: `Class` é um enum fixo `Vault | Config | Secret` e a ordem faz parte do formato (`manifest.rs:85-95`, lido pelo arquiteto); reusar `vault` traz a regra de conflito `.conflito-*.md` (inofensiva com um dispositivo só), criar variante muda o formato; (b) tamanho real de um Workspace, que decide o custo (o teto de US$ 1/mês do arca vale para o Warden, não para este serviço); (c) se o arca precisa de prefixo por usuário ou se o isolamento fica no intermediário; (d) a identidade: o arca usa frase BIP-39 própria; o TruthID fica em aberto (ADR 0006); (e) se o `ClassEmptied` do arca barra um 1º backup vazio por arquivo acima do teto (o arquiteto leu `engine.rs:1249-1256` e só barra se a ponta anterior tinha entradas; confiança média).
- **O restore do anchor não é totalmente atômico hoje:** o banco é; os anexos são publicados depois do `commit` e podem voltar `RESTORE_INCOMPLETE` (`backup.rs:405-418`, lido pelo arquiteto), e o P43 lista limites abertos (`PENDING.md:58`). O backup pago herda isso, porque o restore novo (decisão 2) é código novo e precisa do mesmo cuidado.
- **Áreas do AGENTS.md §4 tocadas quando houver código:** autenticação, criptografia e chaves, dinheiro (cobrança), infraestrutura e deploy. Cada uma pede confirmação do dono e o `security-auditor` antes de o PR sair de rascunho.
- **Pendências novas:** no anchor (adoção do arca, Fase 5 dele, restore por cópia do SQLite); no arca (registrar que a Fase 5 começou); no arven (substituir o ADR 0004, que manda ser substituído quando o gatilho dispara; rever o 0007; os quatro pontos do gatilho). **Um ADR do anchor não dispara sozinho o gatilho de outro repo:** o arven precisa registrar a escolha no repo dele.
- **Custo de reverter:** baixo agora (só documentos). Depois de haver assinante: trocar a cifra exige re-key por usuário (cada um guarda uma frase BIP-39), e trocar o formato exige migrar os objetos.
- **Não verificado:** que o usuário-alvo paga por backup cifrado (nenhuma conversa com um pagante em potencial foi registrada); como obter a cópia consistente do SQLite; limites de chave restrita por prefixo no Backblaze B2 e `PrefixStore` do `object_store` (o arquiteto afirmou de memória, confiança baixa e média); compatibilidade das dependências (tokio, reqwest, rustls) entre anchor e arca.

## Atualização (2026-12-13): dado de mercado como 2ª fase
Ideia do dono: o operador roda a coleta e serve os dados aos assinantes como um banco pronto, sem o assinante esbarrar em limite de API. Mapeei as fontes do app (`desktop/src-tauri/src/finance_core/*.rs`, `crypto_sources.rs`) e li os termos de seis delas. **Não é parecer jurídico.**
- **A coleta não é um serviço separado:** roda dentro do app, uma vez por dia, a partir do IP do usuário (`ingestion.rs:1-5`). Hoje cada usuário acessa as fontes; coletar e redistribuir passaria a responsabilidade ao operador.
- **Termos lidos:**
  - Yahoo (termos do Yahoo, 2(d)(9), 2(d)(10), 2(e), 2(h)): coleta automatizada, "data feed" e reuso comercial exigem permissão expressa. **Proíbe.**
  - CoinGecko (4.1.6, 6.1.1, 6.2): proíbe redistribuir e copiar Dados; cache de no máximo 24 h; o uso comercial depende do plano, cuja página não li.
  - CVM (`dados.cvm.gov.br/about`): uso livre com "citar a fonte"; os 5 conjuntos em uso declaram a **ODbL 1.0** (lido em 2026-12-13). A ODbL permite uso comercial (cl. 3.1), mas tem **share-alike** (cl. 4.4 e 4.6): uma base derivada usada publicamente pode ter de ser oferecida de graça. **Permite com condições; vender o banco derivado em si é frágil** (ver P45, a confirmar com advogado).
  - SEC EDGAR (`sec.gov/os/accessing-edgar-data`, `privacy.htm`): pode ser copiado e redistribuído; 10 req/s; exige User-Agent. **Permite com condições.**
- **Leituras posteriores (2026-12-13, resumo no P45):** BCB declara ODbL no catálogo (provisório, com "Todos os direitos reservados" no rodapé); Bolsai proíbe redistribuir em massa sem Enterprise; bitcoin-data exige licença paga; CoinMetrics é CC BY-NC no repositório de dados; Frankfurter permite (BCE com atribuição); B3 tem Licença de Distribuição paga (índice da Política Comercial 2026), texto do item 6.1 não lido. **Ainda sem leitura:** Alpha Vantage (PDF), DefiLlama (403), Binance, Bybit, Deribit, ultrasound.money, mempool e blockstream (sem termos achados).
- **Sinal de risco:** a B3 é acessada com User-Agent de navegador (`b3_options.rs:45,263`; `b3_taxa_swap.rs:32,113`), ou seja, raspagem do site, não um canal contratado.
- **Decisão do dono (2026-12-13), na recomendação da IA:** o servidor serve só **dado derivado de órgão público** (CVM e SEC; BCB depois de lido), já interpretado e pronto para uso. As **cotações continuam sendo coletadas pelo app, do IP do usuário**, como hoje. Redistribuir Yahoo, B3 ou CoinGecko fica **fora** sem licença própria e sem parecer jurídico.
- **Privacidade:** o app deve baixar o conjunto inteiro publicado, e não consultar ticker a ticker. Consulta por ticker revelaria ao operador a carteira do assinante e furaria a premissa de que o servidor não vê dados do usuário.
- **Não verificado:** em qual tabela cada fonte cai (inferi que o Yahoo alimenta `stock_quotes` e `stock_price_history`); a licença de cada conjunto da CVM; se a proibição do Yahoo alcança o endpoint não oficial; que o assinante paga por dado derivado da CVM.
- **O backup também precisa excluir essas tabelas de mercado** (dado regenerável, a maior parte do arquivo), o que complica a decisão 2 (cópia do SQLite) e favorece "só as tabelas do usuário".

## Revisão
Leitura do agente `arquiteto` em 2026-12-13: a fronteira arca / arven / anchor estava certa; achou cinco pontos importantes, três deles conferidos na fonte por quem escreve este ADR (`backup.rs:343-351`, `scan.rs:16`, `s3.rs:29-41`). O dono escolheu, em 2026-12-13, a cópia do SQLite com anexos e o intermediário fino, em vez do JSON inteiro e da chave S3 por assinante que a 1ª versão deste ADR propunha. O resto da revisão (os pontos de leitura do arquiteto marcados "lido pelo arquiteto") não foi conferido por mim.

## Atualização (2026-12-13): o intermediário tem ADR próprio
A decisão 3 foi detalhada no [ADR 0019 do arca](https://github.com/Arven-Labs/arca/blob/main/project/adr/0019-gateway-hospedado-do-contrato-arca-v1.md) (PR arca#501): o intermediário é o crate `arca-gateway`, no repo do arca; token assinado de 1 h verificado offline; cota por tabela de objetos em SQLite; prefixo por conta aplicado pelo servidor. **Decidido pelo dono nesta data:** ao cancelar, só a gravação é cortada e a leitura continua por um prazo de retenção (prazo a fixar). Isto corrige o texto acima em dois pontos: o entitlement não é checado só no `PUT` (o token vale também para leitura, com escopo `backup:ro`), e o intermediário não é "fino" no sentido de sem estado (guarda a cota). O formato do token é do arven e ainda não tem item no PENDING dele (o P-04 e o P-05 de lá são gateway de cobrança e stack).
