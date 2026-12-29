# Publicar uma release do desktop (runbook)

> Criado na Sessão 326 (P9, PR B). Cobre o `desktop/`. O APK do mobile segue os jobs `apk-build` e `apk-sign` do mesmo `build.yml`; a chave dele está na seção "Chave do APK".
> O que este runbook **não** prova está na última seção. Leia antes de confiar nele.

## Como o updater funciona (uma tela)
- O app (`desktop/src-tauri/tauri.conf.json`, `plugins.updater`) consulta `https://github.com/Arven-Labs/anchor/releases/latest/download/latest.json`.
- `latest/download` só resolve para release **publicada** (não rascunho, não pré-release). Rascunho dá 404 e o app mostra "No releases published yet".
- O `latest.json` lista, por plataforma, a URL do pacote e o conteúdo do `.sig`. O app baixa o pacote e confere o `.sig` contra a `pubkey` da config **antes** de instalar. Assinatura recusada = nada instala.
- Pacotes que o updater usa: Linux `.AppImage`, Windows `.msi`/`-setup.exe`, macOS `.app.tar.gz`. O `.deb` e o `.dmg` são só instaladores para humanos e **não** se atualizam sozinhos.

## Publicar uma versão
1. **Subir a versão** em `desktop/src-tauri/tauri.conf.json` (`version`) e, para não divergir, em `desktop/src-tauri/Cargo.toml` e `desktop/package.json`. PR normal, CI verde, merge.
2. **Ensaiar sem tag** (recomendado): `gh workflow run build.yml --ref main`, depois `gh run watch <id>`. Nenhuma release é criada; os pacotes sobem como artefato, **sem assinatura** (`gh run download <id>`). Na `main`, o run para duas vezes à espera da sua aprovação (o `gh run watch` fica parado): no `updater-sign`, que assina os pacotes, confere com o `.github/release/signing.pub` e **descarta tudo**; e depois no `apk-sign`, que gera um APK assinado com a chave definitiva, baixável por 1 dia (ver "Chave do APK"). Recusar termina o run como falha, sem afetar os pacotes; recusar o `updater-sign` também pula o `apk-sign`. Em outra branch os dois são pulados.
3. **Criar a tag igual à versão**: `git tag v<versão> && git push origin v<versão>`. O workflow recusa a tag se ela não bater com a `version` do `tauri.conf.json` (`v0.2.0` exige `"version": "0.2.0"`).
4. Depois dos 3 SO, o job `updater-sign` **espera a sua aprovação** (aba Actions, "Review deployments"); aprovado, ele assina os pacotes e cria uma **release em rascunho** com eles, os `.sig` e o `latest.json` (os pacotes que ele recebe valem 7 dias; vencidos e com a release ainda não publicada, refaça o run inteiro, `gh run rerun <id>`, não testado). Se um SO falhar não há rascunho nenhum: `gh run rerun <id> --failed`. Refazer o `updater-sign` depois de o APK estar anexado refaz o `apk-sign`, que falha por nome repetido (o APK do rascunho continua o anterior). Depois o job `apk-sign` pede **uma segunda aprovação**: o APK que ele assina é um artefato de 7 dias, contados do fim do `apk-build`. Passado o prazo, refaça **só o job `apk-build`** (`gh run view <id> --json jobs --jq '.jobs[]|{name,databaseId}'` e `gh run rerun --job <databaseId>`; o GitHub refaz junto o `apk-sign`; não testado). Se a release já foi publicada sem o APK, isso não resolve (o `apk-sign` só anexa a rascunho): o APK sai na próxima versão, ou você volta a release a rascunho antes (ver "Se a release publicada estiver errada"). **Não use "Re-run all jobs" nem refaça jobs depois de publicar:** anexar de novo trocaria os pacotes e os `.sig` da release no ar. O `updater-sign` recusa release publicada, **mas só em tag cujo commit já tem essa conferência**, porque o run usa o workflow daquele commit. **`v0.1.0`, `v0.1.1` e `v0.2.0` seguem desprotegidas** (nelas o job `apk` também substitui o APK): não refaça os runs nem dispare o `build.yml` sobre essas tags, e só crie tag nova em commit que tenha a conferência. Release publicada sem o pacote de um SO também não se completa com rerun: publique uma versão maior. **Olhe** o rascunho: os 3 SO e o APK presentes, `latest.json` com `version` certa e as 3 plataformas.
5. **Publicar** (só você, é o ponto sem volta): antes, confira que não há run do `build.yml` em andamento para a tag (publicar enquanto o `updater-sign` anexa escapa da recusa do passo 4). `gh release edit v<versão> --draft=false`. A partir daí `latest/download/latest.json` aponta para ela e os apps instalados passam a oferecer a atualização.
6. **Registrar** em `SESSIONS.md`: a versão, o run do workflow e o que foi (ou não) verificado.

## Actions do `build.yml`
Estão fixadas por SHA, então correção de segurança não chega sozinha. Antes de uma release, confira se há versão nova (`gh api repos/<dono>/<action>/releases/latest`), atualize o SHA e o comentário num PR e ensaie (passo 2). O `rust-toolchain` usa um SHA da `master` com `toolchain: stable`.

## Se a release publicada estiver errada
- Não apague a tag nem force push. Despublique voltando ao rascunho (`gh release edit v<versão> --draft=true`): o endpoint volta a dar 404 (ou aponta para a release publicada anterior) e ninguém mais recebe a oferta. Quem já atualizou não volta atrás; corrija e publique uma versão **maior**. Em rascunho o `updater-sign` volta a aceitar a tag: não refaça o run, senão o mesmo número de versão passa a ter dois conteúdos.

## Custódia da chave de assinatura
- A chave **privada** vive só nos secrets do environment `release` (`UPDATER_PRIVATE_KEY` e `UPDATER_PRIVATE_KEY_PASSWORD`) e na cópia de segurança do dono, **fora** do repo e fora do workspace. Nunca em log, artefato, issue ou commit. O workflow só a expõe no `env` do passo "Assina os pacotes" do `updater-sign`; o job que compila não a vê. Durante a troca (P55) há também os 2 `UPDATER_NEXT_*`, lidos só pelo passo "Prova o segredo novo"; não use os comandos abaixo nela, siga "Trocar a chave do updater". Gravar (no seu terminal; o primeiro lê o arquivo da chave, o segundo pede a senha): `gh secret set UPDATER_PRIVATE_KEY -R Arven-Labs/anchor --env release < <arquivo da chave>` e `gh secret set UPDATER_PRIVATE_KEY_PASSWORD -R Arven-Labs/anchor --env release`.
- Depois de gravar, `gh secret list -R Arven-Labs/anchor --env release` lista os 2 `UPDATER_*`, e `gh secret list -R Arven-Labs/anchor` **não** pode listar nenhum (sem `--env` o job funcionaria, com a chave legível por qualquer workflow).
- **Segredos antigos (P53):** `TAURI_SIGNING_PRIVATE_KEY` e `_PASSWORD`, no **repositório**, foram apagados em 2026-12-28, depois do ensaio verde na `main` (run `52167567547`). Eram a última cópia da chave antiga.
- A chave **pública** está na `pubkey` do `tauri.conf.json` (repo público, tudo bem). ID da chave: `0EB8A4DD9F7B0282`.
- **A chave atual não tem cópia** (Sessão 535, decisão do dono: a anterior, `29CF5A240EEE7800`, se perdeu e só o dono usa o app). Vive só no environment. Antes do primeiro usuário de fora, troque por uma com cópia (P55). Quem instalou até a `v0.2.0` reinstala à mão uma vez.
- **Perdeu a chave privada:** ninguém recebe mais atualização automática, porque os apps instalados só aceitam a chave antiga. Saída: gerar um par novo, publicar uma versão manualmente (instalador baixado) com a `pubkey` nova (igual no `signing.pub`, senão o `updater-sign` falha) e orientar quem tem o app a reinstalar. Por isso a cópia de segurança importa.
- **Chave vazou (ou suspeita):** trate como incidente. Gere um par novo (`updater-key.sh gerar`), troque os 2 secrets do environment `release`, troque a `pubkey` e o `signing.pub` juntos (a versão-ponte não serve: a chave antiga não é mais confiável) e publique uma versão nova **por reinstalação manual**; a chave antiga continua aceita pelos apps antigos, então até todos reinstalarem existe uma janela de risco. Despublique releases suspeitas.
- Trocar a senha ou a chave é decisão sua e entra no §4 do `AGENTS.md` (chaves e CI/deploy): peça confirmação antes de mexer nos secrets.

## Trocar a chave do updater (versão-ponte, P55)
O app instalado confere a atualização só com a `pubkey` que ele traz. Enquanto a chave antiga estiver no GitHub, uma versão assinada com ela pode levar a `pubkey` nova, e ninguém reinstala.

**A chave antiga não é sobrescrita:** a nova entra em segredos com outro nome. Não apague nem regrave `UPDATER_PRIVATE_KEY`.

1. **Gerar (dono, no PC dele, nunca na máquina dos agentes).** Precisa de Docker (sem `sudo`) e do repo atualizado. Antes, crie no gerenciador de senhas uma senha de 20 caracteres ou mais e monte o pendrive. Se ele já tiver a pasta `anchor-updater-key` de uma troca anterior, renomeie-a.
   ```bash
   cd /home/masterlxz/Documents/workspace/anchor && git switch main && git pull --ff-only && bash .github/release/updater-key.sh gerar
   ```
   O script pede a pasta do pendrive e a senha (cole só quando aparecer `Password:`), gera e testa a chave, grava em `~/anchor-updater-key` e no pendrive e mostra duas linhas públicas (`PUBKEY` e `PROVA`). Se falhar antes de dizer "Pronto", siga a mensagem.
2. **Guardar.** No gerenciador (com 2FA): o conteúdo de `anchor-updater.key`, a senha, o conteúdo de `anchor-updater.key.pub` e de `publico.txt`, e a data (para testar de novo depois de apagar a pasta, o `.pub` volta como 3º argumento).
3. **Testar as duas cópias**, com os comandos que o script imprime: ejete e reconecte o pendrive e teste a chave dele; depois salve num arquivo o que o gerenciador devolve e teste esse arquivo.
4. **Segredos novos (dono), antes da ponte.** Com as duas cópias testadas, no mesmo PC (precisa do `gh` logado; o segundo comando pede a senha sem mostrá-la):
   ```bash
   gh secret set UPDATER_NEXT_PRIVATE_KEY -R Arven-Labs/anchor --env release < ~/anchor-updater-key/anchor-updater.key
   gh secret set UPDATER_NEXT_PRIVATE_KEY_PASSWORD -R Arven-Labs/anchor --env release
   ```
   Pela página é o mesmo: Settings → Environments → `release` (nunca "Repository secrets"), com a chave **sem quebra de linha**. Depois mande ao assistente **só as linhas `PUBKEY` e `PROVA`** (são o `publico.txt`) e só então apague o arquivo restaurado e a pasta `~/anchor-updater-key`.

   Para regravar depois, com a chave salva do gerenciador num arquivo (**nunca** em `UPDATER_PRIVATE_KEY`, que é a chave antiga e não tem cópia):
   ```bash
   [ -s ARQUIVO ] && tr -d '[:space:]' < ARQUIVO | gh secret set UPDATER_NEXT_PRIVATE_KEY -R Arven-Labs/anchor --env release
   gh secret set UPDATER_NEXT_PRIVATE_KEY_PASSWORD -R Arven-Labs/anchor --env release
   ```
5. **Versão-ponte (assistente):** antes do PR, confere onde os segredos caíram (`gh secret list -R Arven-Labs/anchor --env release` lista os dois `UPDATER_NEXT_*`; `gh secret list -R Arven-Labs/anchor` não pode listar nenhum, senão o job leria um segredo de repositório sem avisar). PR que troca a `pubkey` do `tauri.conf.json`, sobe a versão e acrescenta em `.github/release/` o `bridge-version` (a versão) e o `bridge-proof.sig` (a linha `PROVA`). O `signing.pub` **não muda**. **Antes do merge, o dono compara a `pubkey` inteira do diff com a do gerenciador.** Depois: ensaio, tag e publicação como sempre. No ensaio, o passo "Prova o segredo novo" tem de dizer que o segredo casa; se recusar, não publique: regrave os dois `UPDATER_NEXT_*` com os comandos de regravação do passo 4 e refaça só o job que falhou (`gh run rerun <run> --failed`, enquanto os pacotes do run existirem). Nenhuma outra versão sai entre este passo e o 6 (o `updater-sign` recusa).
6. **Fechar (assistente), depois de publicada:** PR que faz o `updater-sign` usar os segredos `UPDATER_NEXT_*`, põe a chave pública nova no `signing.pub` e apaga o `bridge-version` e o `bridge-proof.sig`. O mesmo PR tira o passo "Prova o segredo novo" e atualiza os nomes em "Custódia da chave de assinatura". O ensaio na `main` prova que o segredo novo casa. Os segredos antigos só saem depois de um app atualizado pela ponte ter aberto.

Quem não atualizar para a versão-ponte antes de sair a seguinte precisa reinstalar. **Se a ponte sair com defeito** (a correção assinada com a chave antiga exige subir o `bridge-version` para a versão dela), o `latest.json` é um só: uma versão assinada com a chave antiga atualiza quem não a instalou, e uma assinada com a nova, quem instalou; o outro grupo instala à mão.

## Chave do APK (P52)
Todo APK de release é assinado pela mesma chave, guardada no environment `release` do GitHub. O Android só atualiza por cima quando o certificado é o mesmo.

- **Como o workflow a usa:** `apk-build` compila sem segredo nenhum (assinado com debug); `apk-sign` espera a sua aprovação, confere o hash do arquivo, assina e compara o certificado com `mobile/android/release-cert.sha256`. Aprovar **não** revisa o conteúdo: uma dependência maliciosa entraria no APK (só não levaria a chave).
- **Ensaio:** `gh workflow run build.yml --ref main`, aprove o `updater-sign`, depois o `apk-sign` (que só começa se o primeiro passar), e baixe o artefato `apk-signed`. O repo é público: até ser apagado (ou 1 dia), o APK assinado pode ser baixado por qualquer conta do GitHub.
- **Instalação:** quem tem um APK até a `v0.2.0` (certificados de debug) precisa **desinstalar uma vez** antes de instalar o primeiro assinado, o que remove do celular os dados do app. O APK de teste do `ci-mobile.yml` é de debug e não instala por cima do de release.
- **Perdeu a chave ou a senha:** quem instalou o app terá de desinstalar para atualizar.
- **Vazou (ou suspeita):** trate como incidente. Gere outra chave, troque os 2 segredos e o `release-cert.sha256`, e publique uma versão que exige reinstalar. A rotação sem reinstalar (`apksigner rotate`) não é suportada por este workflow (a conferência recusa mais de um certificado), e o Android a desaconselha até a API 31.

### A chave atual e a cópia dela
Gerada em 2026-12-27 (Sessão 529) **na máquina onde rodam os agentes**, com confirmação do dono; os 2 segredos estão no environment, o ensaio da Sessão 530 assinou com ela e o dono decidiu mantê-la. Em `~/anchor-apk-key/` ficaram `anchor-release.p12` e `senha.txt`. **Falta:** copiar os dois para fora desta máquina (gerenciador de senhas e o lugar da chave do updater), conferir a cópia e apagar a pasta **antes da primeira release** (até lá, trocar de chave não custa nada a ninguém, porque nenhum APK público saiu com esta). O GitHub não devolve um segredo gravado. Enquanto a pasta existir, qualquer programa do seu usuário a lê, e a aprovação do job não protege contra uma chave copiada. Apagar a pasta não desfaz uma cópia já feita (nem um snapshot da VM no host, se existir); se isso for inaceitável, gere outra no seu PC **antes da primeira release assinada**, quando a troca ainda não custa reinstalação a ninguém.

Conferir a cópia. A senha pedida é a do `senha.txt`; a linha `SHA256:` tem de bater com `mobile/android/release-cert.sha256` (ignore os dois-pontos e a caixa):
```bash
printf 'Pasta da copia: '; read -r c && docker run --rm -it --network none --user "$(id -u):$(id -g)" -v "$c:/k:ro" eclipse-temurin@sha256:1d0ac6d98a063ae0e3971141faa815077dbf7a76aff7759fd1123d7256307ca9 keytool -list -v -keystore /k/anchor-release.p12 -alias anchor
```

### Gerar outra chave (troca ou vazamento)
O environment `release` e o ruleset de tags já existem (Sessão 528). Rode **num mesmo terminal do seu PC, não na máquina dos agentes** (o passo 2 usa o `$IMG` do passo 1; Docker e `gh`). Guarde a cópia nova com a data no nome, sem sobrescrever a da chave em uso. O passo 1 foi testado com senha descartável; o prompt interativo, não. Se `~/anchor-apk-key` ainda existir, o `mkdir` falha e nada é sobrescrito: tire a pasta antiga antes.

1. Gerar. A senha é pedida no prompt; guarde-a no gerenciador de senhas.
   ```bash
   IMG=eclipse-temurin@sha256:1d0ac6d98a063ae0e3971141faa815077dbf7a76aff7759fd1123d7256307ca9
   d="$HOME/anchor-apk-key" && mkdir -m 700 "$d" && docker run --rm -it --network none --user "$(id -u):$(id -g)" -v "$d:/k" "$IMG" keytool -genkeypair -keystore /k/anchor-release.p12 -storetype PKCS12 -alias anchor -keyalg RSA -keysize 4096 -validity 10000 -dname CN=Anchor && chmod 600 "$d/anchor-release.p12"
   ```
2. Copiar `~/anchor-apk-key/anchor-release.p12` para o lugar da chave do updater, abrir a **cópia** e anotar a linha `SHA256:`.
   ```bash
   printf 'Pasta da copia: '; read -r c && docker run --rm -it --network none --user "$(id -u):$(id -g)" -v "$c:/k:ro" "$IMG" keytool -list -v -keystore /k/anchor-release.p12 -alias anchor
   ```
3. Gravar os segredos **no environment** (sem `--env` virariam segredos do repositório, legíveis por qualquer workflow). O segundo comando pede a senha.
   ```bash
   base64 -w0 "$HOME/anchor-apk-key/anchor-release.p12" | gh secret set ANDROID_KEYSTORE_BASE64 -R Arven-Labs/anchor --env release
   gh secret set ANDROID_KEYSTORE_PASSWORD -R Arven-Labs/anchor --env release
   ```
   Conferir onde caíram: o primeiro comando lista os 2 `ANDROID_*`; o segundo **não** pode listar nenhum `ANDROID_*` (o workflow funcionaria do mesmo jeito, com a chave exposta a qualquer branch). Os 2 `UPDATER_*` são do updater e também ficam no environment (ver "Custódia da chave de assinatura").
   ```bash
   gh secret list -R Arven-Labs/anchor --env release
   gh secret list -R Arven-Labs/anchor
   ```
4. Gravar a impressão em `mobile/android/release-cert.sha256`: só os 64 dígitos da linha `SHA256:` (com ou sem os dois-pontos, sem o rótulo). Ela é pública. Sem esse arquivo o `apk-sign` falha. Se for pedir ao assistente, mande só essa linha, nunca a senha, o `.p12` ou o base64.

## O que este runbook NÃO prova
- A **instalação e o reinício reais** do app a cada versão: o E2E (Sessão 322) prova baixar e verificar a assinatura contra um servidor local, e o único ciclo real registrado é o 0.1.0 → 0.1.1 no Linux (abaixo).
- Os `.sig` são conferidos contra o `signing.pub` pelo `updater-sign`; o **anexo à release** (só em tag) não é exercido pelo ensaio. Assinar não revisa o conteúdo: uma dependência maliciosa entraria no pacote (só não levaria a chave).
- A **atualização do APK** num aparelho: cada release até a `v0.2.0` saiu com um certificado de debug diferente (P52), e só duas releases assinadas com a chave permitem prová-la.
- O macOS Intel (a matriz só tem `aarch64`) e assinatura de código do SO (Apple/Microsoft: o aviso "desenvolvedor desconhecido" continua).
- A atualização no Windows e no macOS: só a máquina do dono (Linux) é testada de ponta a ponta.

## O que a primeira release (`v0.1.0`, Sessão 338) provou
- O rascunho com tag existe com os pacotes, os `.sig`, o APK e o `latest.json` (`version` 0.1.0, 9 entradas de plataforma, todas com assinatura; o `tauri-action` gera e anexa o `latest.json`). Run 43343721100.
- O passo "Tag igual à versão do app" roda e passa num runner.
- Depois de publicar, `releases/latest/download/latest.json` responde 200 e os URLs do `.AppImage`, `.app.tar.gz` e `.msi` respondem 200.
- O campo `notes` do `latest.json` sai vazio: o app não mostra texto de novidades.
- **Primeiro ciclo de atualização (Sessão 339), Linux:** com a `v0.1.1` publicada (run 43349793206), o dono abriu o `.AppImage` da 0.1.0 e a atualização funcionou até reiniciar na 0.1.1 (relato dele; o assistente não viu a tela). Só o Linux foi testado; Windows e macOS seguem sem prova de ponta a ponta.
- O `.AppImage` atualizado continua com o nome da versão antiga: o updater substitui o arquivo no lugar.
