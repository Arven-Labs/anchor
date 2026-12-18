import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { $, $$, browser, expect } from "@wdio/globals";
import { byId, clickCentered, enterWorkspace, textOf, waitForText } from "./helpers.mjs";

// P44 (f), PR B (ADR 0012) — a tela da chave do backup cifrado em Settings → Backup. Só aparece com o
// módulo `backup` ligado. O keyring é o verdadeiro do sistema (o CI sobe um Secret Service no
// `dbus-run-session`); por isso o spec assume um keyring sem a chave `anchor`/`backup-key-v1` (um
// runner novo a cada execução). O `wdio.conf.mjs` isola `XDG_DATA_HOME` num diretório temporário por
// worker: `anchor-backup-state/` mora em `$XDG_DATA_HOME/com.masterlxz.anchor`, nunca no home real.
const WORKSPACE = "E2E Backup Key";
// O keyring é o real (CI sobe um Secret Service descartável no `dbus-run-session`): fora do CI o
// spec é pulado, para não gravar uma chave de teste no keyring da máquina de quem desenvolve.
const disposableKeyring = process.env.ANCHOR_E2E_DISPOSABLE_KEYRING === "1";
const dataHome = process.env.XDG_DATA_HOME || path.join(os.homedir(), ".local", "share");
const appDataDir = path.join(dataHome, "com.masterlxz.anchor");
const stateDir = path.join(appDataDir, "anchor-backup-state");
const swapDir = path.join(appDataDir, "anchor-backup-swap-v1");
const tempDirs = [];

function tempFolder() {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "anchor-e2e-backup-"));
  tempDirs.push(dir);
  return dir;
}

async function openSettingsSection(name) {
  if (!(await byId("settings-back").isExisting())) {
    await byId("open-settings").click();
    await byId("settings-back").waitForDisplayed({ timeout: 20_000 });
  }
  await byId(`settings-section-${name}`).click();
}

async function useFolder(folder) {
  const input = byId("backup-key-folder");
  await input.waitForDisplayed({ timeout: 15_000 });
  await input.clearValue();
  await input.setValue(folder);
  const use = byId("backup-key-use-folder");
  await use.waitForEnabled({ timeout: 10_000 });
  await clickCentered(use);
}

async function errorText() {
  await byId("backup-key-error").waitForDisplayed({ timeout: 15_000 });
  return textOf(byId("backup-key-error"));
}

// Stub do comando nativo `plugin:dialog|open` na borda do IPC do Tauri (o diálogo GTK em si não é
// dirigido pelo WebDriver). O plugin chama `invoke('plugin:dialog|open', { options })`, que o
// `ipc.js` do Tauri envia por `fetch` ao protocolo `ipc`; trocar `window.fetch` deixa o comando real
// de salvar (`save_backup_folder`) e o keyring rodando de verdade. O `browser.refresh()` restaura o
// fetch original junto com o resto da página.
async function stubFolderDialog(mode, folder = null) {
  await browser.execute(
    (dialogMode, pickedFolder) => {
      if (!window.__anchorOriginalFetch) window.__anchorOriginalFetch = window.fetch;
      const originalFetch = window.__anchorOriginalFetch;
      window.__anchorDialogCalls = [];
      window.__anchorDialogMode = dialogMode;
      window.__anchorDialogFolder = pickedFolder;
      window.fetch = function (input, init) {
        const url = typeof input === "string" ? input : input?.url ?? "";
        let command = "";
        try {
          command = decodeURIComponent(new URL(url).pathname.replace(/^\//, ""));
        } catch {
          command = "";
        }
        if (command !== "plugin:dialog|open") {
          return originalFetch.call(window, input, init);
        }
        let body = null;
        try {
          body = typeof init?.body === "string" ? JSON.parse(init.body) : null;
        } catch {
          body = null;
        }
        window.__anchorDialogCalls.push({ body });
        const ok = window.__anchorDialogMode !== "error";
        const payload =
          window.__anchorDialogMode === "error"
            ? "dialog failed"
            : window.__anchorDialogMode === "pick"
              ? window.__anchorDialogFolder
              : null;
        return Promise.resolve({
          headers: {
            get(name) {
              const key = String(name).toLowerCase();
              if (key === "tauri-response") return ok ? "ok" : "err";
              if (key === "content-type") return "application/json";
              return null;
            },
          },
          json: () => Promise.resolve(payload),
        });
      };
    },
    mode,
    folder,
  );
}

async function folderDialogCalls() {
  return browser.execute(() => window.__anchorDialogCalls ?? []);
}

async function restoreFetch() {
  await browser.execute(() => {
    if (window.__anchorOriginalFetch) {
      window.fetch = window.__anchorOriginalFetch;
      delete window.__anchorOriginalFetch;
    }
  });
}

(disposableKeyring ? describe : describe.skip)("Anchor — chave do backup cifrado", () => {
  after(() => {
    // remove também o preparo do swap (cópia do banco em claro) e o que mais o teste criou sob o
    // XDG_DATA_HOME descartável; o keyring do daemon é descartável e fica até o fim do job.
    fs.rmSync(appDataDir, { recursive: true, force: true });
    for (const dir of tempDirs) fs.rmSync(dir, { recursive: true, force: true });
  });

  it("com o módulo backup desligado a seção não aparece; ligado, aparece sem pasta escolhida", async () => {
    await enterWorkspace(WORKSPACE);
    await openSettingsSection("Backup");
    // Premissa: a seção Backup sempre tem o arquivo de Workspace; só a chave é condicionada ao módulo.
    await byId("workspace-file-section").waitForDisplayed({ timeout: 15_000 });
    expect(await byId("backup-key-section").isExisting()).toBe(false);

    await byId("settings-section-Modules").click();
    await byId("module-toggle-backup").waitForDisplayed({ timeout: 20_000 });
    await clickCentered(byId("module-toggle-backup"));
    await waitForText(byId("module-status-backup"), (text) => text === "On", "o módulo backup deveria ligar");

    await byId("settings-section-Backup").click();
    await byId("backup-key-section").waitForDisplayed({ timeout: 20_000 });
    await byId("backup-key-folder").waitForDisplayed({ timeout: 10_000 });
    expect(await byId("backup-key-choose-folder").isExisting()).toBe(true);
    // Sem pasta escolhida nenhum comando da chave/backup roda; a checagem de restore pendente
    // (sem pasta) já pode ter rodado e não mostra erro.
    expect(await byId("backup-key-error").isExisting()).toBe(false);
  });

  it("Choose folder... salva a pasta escolhida, cancelar e falhar não mudam a pasta salva, e o caminho recusado pelo backend fica no campo", async () => {
    await openSettingsSection("Backup");
    await byId("backup-key-folder").waitForDisplayed({ timeout: 15_000 });
    const configFile = path.join(appDataDir, "anchor-backup-config.json");
    // Premissa: nenhum caso anterior deste worker salvou pasta.
    expect(fs.existsSync(configFile)).toBe(false);

    // Pasta escolhida no diálogo: vai para o campo, é salva pelo comando real e vira a pasta
    // selecionada (o status consulta essa pasta; só o input preenchido não provaria).
    const folder = tempFolder();
    await stubFolderDialog("pick", folder);
    await clickCentered(byId("backup-key-choose-folder"));
    await browser.waitUntil(
      async () => fs.existsSync(configFile) && (await byId("backup-key-folder").getValue()) === folder,
      { timeout: 15_000, timeoutMsg: "a pasta escolhida no diálogo deveria aparecer e ser salva" },
    );
    const calls = await folderDialogCalls();
    expect(calls).toHaveLength(1);
    expect(calls[0].body).toEqual({ options: { directory: true, multiple: false } });
    expect(JSON.parse(fs.readFileSync(configFile, "utf8"))).toEqual({
      version: 1,
      destination: { type: "local", store_dir: folder },
    });
    await byId("backup-key-new-folder").waitForDisplayed({ timeout: 15_000 });

    // Cancelar (null) não mexe no campo nem no arquivo salvo.
    const saved = fs.readFileSync(configFile, "utf8");
    await stubFolderDialog("cancel");
    await clickCentered(byId("backup-key-choose-folder"));
    await browser.waitUntil(async () => (await folderDialogCalls()).length === 1, {
      timeout: 15_000,
      timeoutMsg: "o clique em Choose folder... deveria chamar plugin:dialog|open",
    });
    expect(await byId("backup-key-folder").getValue()).toBe(folder);
    expect(fs.readFileSync(configFile, "utf8")).toBe(saved);

    // Falha ao abrir o diálogo mostra o aviso aprovado e não muda nada.
    await stubFolderDialog("error");
    await clickCentered(byId("backup-key-choose-folder"));
    await waitForText(
      byId("backup-key-error"),
      (text) => text === "Anchor could not open the folder picker. Type the folder path instead.",
      "a falha do diálogo deveria mostrar o aviso de digitar o caminho",
    );
    expect(await byId("backup-key-folder").getValue()).toBe(folder);
    expect(fs.readFileSync(configFile, "utf8")).toBe(saved);

    // Pasta recusada pelo backend (data_dir): o caminho escolhido fica no campo (setFolderInput
    // antes do save), o erro é o de sobreposição e o arquivo salvo continua o anterior.
    await stubFolderDialog("pick", appDataDir);
    await clickCentered(byId("backup-key-choose-folder"));
    await waitForText(
      byId("backup-key-error"),
      (text) =>
        text ===
        "The backup folder must not be inside, equal to, or contain Anchor's data folder or the live database. Choose another folder.",
      "pasta dentro do data_dir deveria ser recusada pelo backend",
    );
    expect(await byId("backup-key-folder").getValue()).toBe(appDataDir);
    expect(fs.readFileSync(configFile, "utf8")).toBe(saved);
    await restoreFetch();
  });

  it("com estado local e sem backups pede a frase e recusa; sem estado volta a pedir chave nova", async () => {
    await openSettingsSection("Backup");
    // Premissa: o módulo continua ligado nesta sessão.
    await byId("backup-key-section").waitForDisplayed({ timeout: 20_000 });
    fs.mkdirSync(stateDir, { recursive: true });
    const folder = tempFolder();
    await useFolder(folder);

    await byId("backup-key-restore-phrase").waitForDisplayed({ timeout: 20_000 });
    await byId("backup-key-restore-phrase").setValue("abandon");
    await clickCentered(byId("backup-key-restore-submit"));
    await waitForText(
      byId("backup-key-error"),
      (text) => text.includes("no backups to check the phrase against"),
      "pasta sem manifest deveria recusar a frase com NoBackupsToCheck",
    );

    fs.rmSync(stateDir, { recursive: true, force: true });
    const refresh = byId("backup-key-refresh");
    await refresh.waitForEnabled({ timeout: 15_000 });
    await clickCentered(refresh);
    await byId("backup-key-new-folder").waitForDisplayed({ timeout: 15_000 });
  });

  it("recusa caminho relativo, exige a confirmação de pasta nova, cancela e recria, e grava a chave só com as palavras certas", async () => {
    await useFolder("relative/folder");
    expect(await errorText()).toContain("full path");

    const folder = tempFolder();
    await useFolder(folder);
    const checkbox = byId("backup-key-new-folder");
    await checkbox.waitForDisplayed({ timeout: 15_000 });
    const create = byId("backup-key-create");
    expect(await create.isEnabled()).toBe(false);
    await clickCentered(checkbox);
    await create.waitForEnabled({ timeout: 10_000 });

    // 1ª frase: ler e cancelar; o pendente some e a tela volta a oferecer chave nova.
    await clickCentered(create);
    const firstWords = await readPhrase();
    expect(firstWords).toHaveLength(24);
    await clickCentered(byId("backup-key-cancel"));
    await checkbox.waitForDisplayed({ timeout: 15_000 });
    expect(await byId("backup-key-phrase").isExisting()).toBe(false);

    // 2ª frase: confirmar com palavra errada mantém o pendente; com as certas grava a chave.
    await clickCentered(checkbox);
    await create.waitForEnabled({ timeout: 10_000 });
    await clickCentered(create);
    const words = await readPhrase();
    expect(words).toHaveLength(24);
    await clickCentered(byId("backup-key-wrote-phrase"));

    const answerIds = await Promise.all(
      (await elementsOf('[data-testid^="backup-key-answer-"]')).map((el) => el.getAttribute("data-testid")),
    );
    expect(answerIds).toHaveLength(3);
    const positions = answerIds.map((id) => Number(id.replace("backup-key-answer-", "")));
    expect(positions.every((p) => p >= 1 && p <= 24)).toBe(true);

    const firstPosition = positions[0];
    await byId(`backup-key-answer-${firstPosition}`).setValue("zzznotaword");
    await byId(`backup-key-answer-${positions[1]}`).setValue(words[positions[1] - 1]);
    await byId(`backup-key-answer-${positions[2]}`).setValue(words[positions[2] - 1]);
    await clickCentered(byId("backup-key-confirm-submit"));
    expect(await errorText()).toContain("do not match the recovery phrase");
    // O pendente continua: a etapa de confirmação segue na tela.
    await byId(`backup-key-answer-${firstPosition}`).waitForDisplayed({ timeout: 10_000 });

    await byId(`backup-key-answer-${firstPosition}`).setValue(words[firstPosition - 1]);
    await clickCentered(byId("backup-key-confirm-submit"));
    const ready = byId("backup-key-ready");
    await ready.waitForDisplayed({ timeout: 25_000 });
    expect(await textOf(ready)).toContain("stored on this computer");
    expect(await byId("backup-key-phrase").isExisting()).toBe(false);
    expect(await byId("backup-key-wrote-phrase").isExisting()).toBe(false);
    const sectionText = await browser.execute(
      () => document.querySelector('[data-testid="backup-key-section"]')?.innerText ?? "",
    );
    expect(sectionText.replace(/\s+/g, " ")).not.toContain(words.join(" "));

    // Persistência em disco (ADR 0013 §4): recarrega a janela (zera o cache do React Query),
    // volta ao Workspace e a pasta salva aparece preenchida/selecionada; status e lista releem.
    const configPath = path.join(appDataDir, "anchor-backup-config.json");
    expect(fs.existsSync(configPath)).toBe(true);
    await browser.refresh();
    const workspaceButton = await $(`//button[normalize-space(.)="${WORKSPACE}"]`);
    await workspaceButton.waitForDisplayed({ timeout: 60_000 });
    await workspaceButton.click();
    await byId("nav-home").waitForDisplayed({ timeout: 30_000 });
    await openSettingsSection("Backup");
    await byId("backup-key-folder").waitForDisplayed({ timeout: 15_000 });
    expect(await byId("backup-key-folder").getValue()).toBe(folder);
    await byId("backup-key-ready").waitForDisplayed({ timeout: 20_000 });
    await byId("backup-empty").waitForDisplayed({ timeout: 20_000 });

    // Config corrompida: a tela mostra o erro do código novo; salvar a pasta de novo substitui o
    // arquivo regular corrompido e o erro some.
    fs.writeFileSync(configPath, "{");
    await browser.refresh();
    const workspaceAgain = await $(`//button[normalize-space(.)="${WORKSPACE}"]`);
    await workspaceAgain.waitForDisplayed({ timeout: 60_000 });
    await workspaceAgain.click();
    await byId("nav-home").waitForDisplayed({ timeout: 30_000 });
    await openSettingsSection("Backup");
    await byId("backup-key-folder").waitForDisplayed({ timeout: 15_000 });
    await waitForText(
      byId("backup-key-error"),
      (text) => text.includes("could not read or save the backup folder setting"),
      "config corrompida deveria mostrar o erro de BACKUP_CONFIG_UNAVAILABLE",
    );
    await useFolder(folder);
    await byId("backup-key-ready").waitForDisplayed({ timeout: 20_000 });
    await browser.waitUntil(async () => !(await byId("backup-key-error").isExisting()), {
      timeout: 15_000,
      timeoutMsg: "o erro de config deveria sumir depois de salvar a pasta",
    });

    // Config mudada por fora com cache quente (sem refresh da janela): a fresca (B) substitui a do
    // cache; apagar o arquivo limpa a pasta em cache em vez de deixá-la na tela.
    const folderB = tempFolder();
    fs.writeFileSync(
      configPath,
      JSON.stringify({ version: 1, destination: { type: "local", store_dir: folderB } }),
    );
    await byId("settings-section-Modules").click();
    await byId("module-toggle-backup").waitForDisplayed({ timeout: 20_000 });
    await openSettingsSection("Backup");
    await byId("backup-key-folder").waitForDisplayed({ timeout: 15_000 });
    await browser.waitUntil(async () => (await byId("backup-key-folder").getValue()) === folderB, {
      timeout: 15_000,
      timeoutMsg: "a config fresca (pasta B) deveria substituir o cache stale",
    });
    fs.rmSync(configPath, { force: true });
    await byId("settings-section-Modules").click();
    await byId("module-toggle-backup").waitForDisplayed({ timeout: 20_000 });
    await openSettingsSection("Backup");
    await byId("backup-key-folder").waitForDisplayed({ timeout: 15_000 });
    await browser.waitUntil(async () => (await byId("backup-key-folder").getValue()) === "", {
      timeout: 15_000,
      timeoutMsg: "config apagada deveria limpar a pasta em cache",
    });
  });

  // Reusa a chave gravada no caso anterior (o keyring é o real e descartável do CI, sem comando
  // para apagar a entrada); por isso este caso mora no mesmo spec e depois da criação da chave.
  it("reusa a chave criada acima: faz backup, lista a versão e prepara o restore deixando o reinício pendente", async () => {
    await openSettingsSection("Backup");
    // Em debug/ANCHOR_DB_PATH o app_data_dir pode não existir ainda; o backup não o cria às
    // escondidas (o scan do arca recusa raiz ausente de propósito), então o teste o prepara.
    fs.mkdirSync(appDataDir, { recursive: true });
    const folder = tempFolder();
    await useFolder(folder);
    await byId("backup-key-ready").waitForDisplayed({ timeout: 20_000 });
    await byId("backup-empty").waitForDisplayed({ timeout: 20_000 });

    await clickCentered(byId("backup-now"));
    const report = byId("backup-report");
    await report.waitForDisplayed({ timeout: 60_000 });
    await waitForText(
      report,
      (text) => text.includes("Backup complete"),
      "o backup deveria dizer que terminou",
    );
    await byId("backup-version-row").waitForDisplayed({ timeout: 20_000 });

    // 2º backup sem mudança: não cria versão nova e a tela diz que nada mudou (lista invalidada).
    await clickCentered(byId("backup-now"));
    await waitForText(
      report,
      (text) => text.includes("Nothing changed"),
      "o 2º backup deveria dizer que nada mudou",
    );
    expect(await elementsOf('[data-testid="backup-version-row"]')).toHaveLength(1);

    await clickCentered(byId("backup-version-restore"));
    await byId("backup-restore-confirm").waitForDisplayed({ timeout: 20_000 });
    const confirmText = await textOf(byId("backup-restore-confirm"));
    expect(confirmText).toContain("This replaces all current data and attachments");
    expect(confirmText).toContain(
      "If you close Anchor before restarting, the restore will be applied the next time you open it",
    );
    await clickCentered(byId("backup-restore-confirm-submit"));
    await byId("backup-restart-prompt").waitForDisplayed({ timeout: 60_000 });
    const promptText = await textOf(byId("backup-restart-prompt"));
    expect(promptText).toContain("Restart Anchor");
    expect(promptText).toContain("If you close Anchor without restarting");
    expect(promptText).toContain("Changes you make before then will be lost");
    expect(await byId("backup-restart-now").isExisting()).toBe(true);
    // Com o pedido pendente o formulário de pasta/backup some, para não parecer que ainda se faz backup.
    expect(await byId("backup-key-folder").isExisting()).toBe(false);
    // O preparo existe no disco (banco restaurado validado) e o marcador guarda o mesmo banco vivo
    // resolvido pelo setup (`resolve_database_path`, aqui o ANCHOR_DB_PATH do E2E). A aplicação da
    // troca em si é coberta pelos testes Rust de `swap`; aqui o E2E prova a recusa do
    // `restart_after_restore` com o preparo adulterado e o texto específico desse comando.
    const markerPath = path.join(swapDir, "pending.json");
    expect(fs.existsSync(markerPath)).toBe(true);
    const marker = JSON.parse(fs.readFileSync(markerPath, "utf8"));
    expect(marker.version).toBe(2);
    expect(marker.destination).toBe("local");
    expect(typeof marker.restored_id).toBe("string");
    const restoredDb = path.join(swapDir, "restored", "anchor-backup-v1", "anchor.db");
    expect(fs.existsSync(restoredDb)).toBe(true);
    const dbPath = process.env.ANCHOR_DB_PATH;
    expect(typeof dbPath).toBe("string");
    expect(marker.db_path).toBe(fs.realpathSync(dbPath));

    // Adultera o banco preparado depois do prepare: o restart verifica antes de reiniciar e
    // recusa sem consumir o marcador, com o texto específico de `command === "restart"`.
    fs.writeFileSync(restoredDb, "tampered after prepare");
    await clickCentered(byId("backup-restart-now"));
    await waitForText(
      byId("backup-key-error"),
      (text) =>
        text ===
        "Anchor could not verify the pending restore. Do not close Anchor; the pending restore files are invalid or were changed.",
      "o restart com preparo adulterado deveria mostrar o erro de verify do BACKUP_SWAP_APPLY_FAILED",
    );
    expect(fs.existsSync(markerPath)).toBe(true);
    await byId("backup-restart-now").waitForEnabled({ timeout: 15_000 });
  });
});

async function elementsOf(selector) {
  return Array.from(await $$(selector));
}

async function readPhrase() {
  const phrase = byId("backup-key-phrase");
  await phrase.waitForDisplayed({ timeout: 25_000 });
  const items = await elementsOf('[data-testid="backup-key-phrase"] li');
  const words = await Promise.all(items.map((item) => textOf(item)));
  return words.map((word) => word.trim()).filter(Boolean);
}
