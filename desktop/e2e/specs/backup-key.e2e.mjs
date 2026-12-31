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

const REMOTE_ACCOUNT = "0190b3c4-5d6e-7f80-9a1b-2c3d4e5f6a7b";
const REMOTE_VERSION_ID = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

function backupConfigPath() {
  return path.join(appDataDir, "anchor-backup-config.json");
}

// Estado limpo entre os casos remotos: sem config, sem marcador de restore pendente e sem o
// estado local dos casos anteriores (os dois primeiros criam uma troca pendente de propósito).
function cleanBackupFixtureForRemote() {
  for (const name of ["anchor-backup-config.json", "anchor-backup-device.json"]) {
    fs.rmSync(path.join(appDataDir, name), { force: true });
  }
  fs.rmSync(swapDir, { recursive: true, force: true });
  fs.rmSync(stateDir, { recursive: true, force: true });
}

function writeRemoteBackupConfig() {
  fs.mkdirSync(appDataDir, { recursive: true });
  fs.writeFileSync(
    backupConfigPath(),
    JSON.stringify({ version: 1, destination: { type: "remote", account_id: REMOTE_ACCOUNT } }),
  );
}

function writeLocalBackupConfig(folder) {
  fs.mkdirSync(appDataDir, { recursive: true });
  fs.writeFileSync(
    backupConfigPath(),
    JSON.stringify({ version: 1, destination: { type: "local", store_dir: folder } }),
  );
}

// Marcador de troca preparada válido (o prompt de reinício só aparece com ele no disco).
function writePendingRestoreMarker() {
  fs.mkdirSync(swapDir, { recursive: true });
  fs.writeFileSync(
    path.join(swapDir, "pending.json"),
    JSON.stringify({
      version: 2,
      destination: "local",
      restored_id: "00".repeat(32),
      db_sha256: "00".repeat(32),
      db_path: fs.realpathSync(process.env.ANCHOR_DB_PATH),
      expected_state: null,
      state_after: null,
      asset_attachments: null,
      thesis_attachments: null,
    }),
  );
}

async function remountBackupSection() {
  await openSettingsSection("Backup");
  await byId("settings-section-Modules").click();
  await byId("settings-section-Backup").click();
  await byId("backup-key-section").waitForDisplayed({ timeout: 20_000 });
}

// Stub dos comandos do app na borda do IPC (`window.fetch` do protocolo `ipc`, o mesmo ponto do
// stub do diálogo): devolve `value`, rejeita com o `AppError` `{code,message}` ou fica pendente,
// sem chamar o Rust. Comandos fora da tabela seguem reais (o `get_backup_config`, o
// `encrypted_restore_pending` e a desconexão sem credencial no keyring são exercidos de verdade).
// `keepCalls` preserva o registro das chamadas de uma troca de tabela no meio do mesmo caso.
async function stubIpc(handlers, keepCalls = false) {
  await browser.execute(
    (table, keep) => {
      if (!window.__anchorOriginalFetch) window.__anchorOriginalFetch = window.fetch;
      const originalFetch = window.__anchorOriginalFetch;
      if (!keep) {
        window.__anchorIpcCalls = [];
        window.__anchorIpcCounts = {};
        window.__anchorGateBusy = false;
      }
      window.__anchorIpcStubs = table;
      window.fetch = function (input, init) {
        const url = typeof input === "string" ? input : input?.url ?? "";
        let command = "";
        try {
          command = decodeURIComponent(new URL(url).pathname.replace(/^\//, ""));
        } catch {
          command = "";
        }
        const stub =
          window.__anchorIpcStubs &&
          Object.prototype.hasOwnProperty.call(window.__anchorIpcStubs, command)
            ? window.__anchorIpcStubs[command]
            : undefined;
        if (stub === undefined) return originalFetch.call(window, input, init);
        let entry = stub;
        if (Array.isArray(stub.sequence)) {
          const turn = window.__anchorIpcCounts[command] ?? 0;
          window.__anchorIpcCounts[command] = turn + 1;
          entry = stub.sequence[Math.min(turn, stub.sequence.length - 1)];
        }
        let body = null;
        try {
          body = typeof init?.body === "string" ? JSON.parse(init.body) : null;
        } catch {
          body = null;
        }
        window.__anchorIpcCalls.push({ command, body });
        // `passthrough`: registra a chamada e deixa o Rust responder.
        if (entry.passthrough) return originalFetch.call(window, input, init);
        if (entry.pending) return new Promise(() => {});
        const ok = entry.error === undefined;
        const payload = ok ? (entry.value ?? null) : entry.error;
        const response = {
          headers: {
            get(name) {
              const key = String(name).toLowerCase();
              if (key === "tauri-response") return ok ? "ok" : "err";
              if (key === "content-type") return "application/json";
              return null;
            },
          },
          json: () => Promise.resolve(payload),
        };
        const delay = entry.delayMs ?? stub.delayMs ?? 0;
        // `gate`: o portão de um só comando da conta (`RemoteAccount::try_begin`), que não espera:
        // quem chega com outro em voo recebe `BACKUP_ACCOUNT_BUSY`.
        if (stub.gate) {
          if (window.__anchorGateBusy) {
            return Promise.resolve({
              headers: {
                get(name) {
                  const key = String(name).toLowerCase();
                  if (key === "tauri-response") return "err";
                  if (key === "content-type") return "application/json";
                  return null;
                },
              },
              json: () => Promise.resolve({ code: "BACKUP_ACCOUNT_BUSY", message: "busy" }),
            });
          }
          window.__anchorGateBusy = true;
          return new Promise((resolve) =>
            setTimeout(() => {
              window.__anchorGateBusy = false;
              resolve(response);
            }, delay),
          );
        }
        if (delay > 0) return new Promise((resolve) => setTimeout(() => resolve(response), delay));
        return Promise.resolve(response);
      };
    },
    handlers,
    keepCalls,
  );
}

async function ipcCalls() {
  return browser.execute(() => window.__anchorIpcCalls ?? []);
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
      (text) => text.includes("could not read or save the backup settings"),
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

  it("remoto: a config remota real mostra a conta conectada e usa só os comandos remotos", async () => {
    cleanBackupFixtureForRemote();
    writeRemoteBackupConfig();
    // Recarrega a janela para começar os casos remotos sem o cache das queries dos casos locais
    // (config/tela anterior) e com o fetch do IPC virgem para o stub.
    await browser.refresh();
    const remoteWorkspace = await $(`//button[normalize-space(.)="${WORKSPACE}"]`);
    await remoteWorkspace.waitForDisplayed({ timeout: 60_000 });
    await remoteWorkspace.click();
    await byId("nav-home").waitForDisplayed({ timeout: 30_000 });
    await stubIpc({
      backup_key_status: { value: "must_type_phrase" },
      list_encrypted_backups: { value: { versions: [], unreadable: 0 } },
      backup_key_status_remote: { value: "ready" },
      list_encrypted_backups_remote: { value: { versions: [], unreadable: 0 } },
    });
    await openSettingsSection("Backup");
    await waitForText(
      byId("backup-remote-account-id"),
      (text) => text === `Connected account: ${REMOTE_ACCOUNT}`,
      "a conta ligada deveria aparecer na tela",
    );
    await waitForText(
      byId("backup-empty"),
      (text) => text === "No backups on the Anchor backup service yet.",
      "a lista vazia remota deveria ter o texto do serviço",
    );
    expect(await byId("backup-destination-local").isEnabled()).toBe(false);
    expect(await textOf(byId("backup-local-needs-disconnect"))).toBe(
      "Disconnect the Anchor backup service before choosing a local backup folder.",
    );
    expect(await byId("backup-key-error").isExisting()).toBe(false);
    const calls = (await ipcCalls()).map((call) => call.command);
    expect(calls).toContain("backup_key_status_remote");
    expect(calls).toContain("list_encrypted_backups_remote");
    expect(calls).not.toContain("backup_key_status");
    expect(calls).not.toContain("list_encrypted_backups");
  });

  it("remoto: trocar de pasta local para o serviço avisa que os backups não são copiados", async () => {
    cleanBackupFixtureForRemote();
    writeLocalBackupConfig(tempFolder());
    await stubIpc({
      connect_backup_account: { value: null },
      backup_key_status_remote: { value: "must_type_phrase" },
    });
    await remountBackupSection();
    await byId("backup-key-folder").waitForDisplayed({ timeout: 15_000 });
    await clickCentered(byId("backup-destination-remote"));
    await byId("backup-switch-warning").waitForDisplayed({ timeout: 15_000 });
    expect(await textOf(byId("backup-switch-warning"))).toContain(
      "Your current backups are stored in the local folder and are not copied to the Anchor backup service. They stay in that folder, and new backups go to the Anchor backup service only.",
    );
    await clickCentered(byId("backup-switch-cancel"));
    await byId("backup-key-folder").waitForDisplayed({ timeout: 15_000 });
    expect(await byId("backup-switch-warning").isExisting()).toBe(false);
    await clickCentered(byId("backup-destination-remote"));
    await byId("backup-switch-warning").waitForDisplayed({ timeout: 15_000 });
    await clickCentered(byId("backup-switch-continue"));
    await byId("backup-remote-connect-button").waitForDisplayed({ timeout: 15_000 });
    const calls = (await ipcCalls()).map((call) => call.command);
    expect(calls).not.toContain("connect_backup_account");
  });

  it("remoto: clicar no serviço enquanto a config ainda recarrega espera a leitura fresca e avisa", async () => {
    cleanBackupFixtureForRemote();
    const folder = tempFolder();
    await stubIpc({
      get_backup_config: {
        sequence: [
          { value: null },
          { value: { type: "local", store_dir: folder }, delayMs: 600 },
        ],
      },
      save_backup_folder: { value: null },
      backup_key_status: { value: "must_type_phrase" },
      backup_key_status_remote: { value: "must_type_phrase" },
      list_encrypted_backups: { value: { versions: [], unreadable: 0 } },
    });
    await remountBackupSection();
    await byId("backup-key-folder").waitForDisplayed({ timeout: 15_000 });
    await byId("backup-key-folder").setValue(folder);
    await clickCentered(byId("backup-key-use-folder"));
    await browser.waitUntil(
      async () => (await ipcCalls()).filter((call) => call.command === "get_backup_config").length >= 2,
      { timeout: 10_000, timeoutMsg: "salvar a pasta deveria invalidar a config e refazê-la" },
    );
    // A segunda leitura ainda está em voo (delayMs): o aviso não pode ser decidido pelo cache null.
    await clickCentered(byId("backup-destination-remote"));
    await byId("backup-switch-warning").waitForDisplayed({ timeout: 15_000 });
    expect(await textOf(byId("backup-switch-warning"))).toContain(
      "Your current backups are stored in the local folder and are not copied to the Anchor backup service. They stay in that folder, and new backups go to the Anchor backup service only.",
    );
    expect(await byId("backup-remote-connect-button").isExisting()).toBe(false);
  });

  it("remoto: conectar espera o navegador e Cancelar chama cancel_backup_login", async () => {
    cleanBackupFixtureForRemote();
    await stubIpc({
      connect_backup_account: { pending: true },
      cancel_backup_login: { value: null },
    });
    await remountBackupSection();
    await clickCentered(byId("backup-destination-remote"));
    await byId("backup-remote-connect-button").waitForDisplayed({ timeout: 15_000 });
    await clickCentered(byId("backup-remote-connect-button"));
    await waitForText(
      byId("backup-remote-connect-button"),
      (text) => text === "Waiting for the browser sign-in...",
      "o botão deveria mostrar a espera do navegador",
    );
    await clickCentered(byId("backup-remote-cancel-login"));
    await browser.waitUntil(
      async () => (await ipcCalls()).some((call) => call.command === "cancel_backup_login"),
      { timeout: 10_000, timeoutMsg: "Cancelar deveria chamar cancel_backup_login" },
    );
    const calls = (await ipcCalls()).map((call) => call.command);
    expect(calls).toContain("connect_backup_account");
  });

  it("remoto: recusa do login mostra o texto aprovado de BACKUP_ACCOUNT_DENIED", async () => {
    cleanBackupFixtureForRemote();
    await stubIpc({
      connect_backup_account: { error: { code: "BACKUP_ACCOUNT_DENIED", message: "denied" } },
    });
    await remountBackupSection();
    await clickCentered(byId("backup-destination-remote"));
    await byId("backup-remote-connect-button").waitForDisplayed({ timeout: 15_000 });
    await clickCentered(byId("backup-remote-connect-button"));
    await waitForText(
      byId("backup-key-error"),
      (text) =>
        text === "The backup service sign-in was denied, or this account cannot use the backup service.",
      "o erro de conta recusada deveria usar o texto aprovado",
    );
  });

  it("remoto: SwapPending ao conectar reabre o pedido de reinício", async () => {
    cleanBackupFixtureForRemote();
    await stubIpc({
      connect_backup_account: { error: { code: "BACKUP_SWAP_PENDING", message: "swap pending" } },
    });
    await remountBackupSection();
    await clickCentered(byId("backup-destination-remote"));
    await byId("backup-remote-connect-button").waitForDisplayed({ timeout: 15_000 });
    // O marcador aparece depois da leitura inicial de `encrypted_restore_pending` (cache false);
    // o erro do connect tem de invalidar essa leitura para o prompt de reinício aparecer.
    writePendingRestoreMarker();
    await clickCentered(byId("backup-remote-connect-button"));
    await byId("backup-restart-prompt").waitForDisplayed({ timeout: 20_000 });
    expect(await byId("backup-restart-now").isExisting()).toBe(true);
    await waitForText(
      byId("backup-key-error"),
      (text) => text === "A restore is already waiting for Anchor to restart. Restart Anchor to finish it.",
      "o erro de SwapPending mantém o texto que aponta o reinício",
    );
  });

  it("remoto: gerar a chave, fazer backup, listar e preparar o restore usam só comandos remotos", async () => {
    cleanBackupFixtureForRemote();
    writeRemoteBackupConfig();
    const phrase = Array.from({ length: 24 }, (_, index) => `word${index + 1}`).join(" ");
    const prepared = {
      id: REMOTE_VERSION_ID,
      created_at: 1766000000000,
      counter: 1,
      files: 2,
      skipped_attachments: 0,
    };
    const version = {
      id: REMOTE_VERSION_ID,
      created_at: 1766000000000,
      counter: 1,
      has_database: true,
      is_tip: true,
    };
    await stubIpc({
      backup_key_status_remote: { value: "may_generate" },
      list_encrypted_backups_remote: { value: { versions: [], unreadable: 0 } },
      begin_backup_key_remote: { value: { phrase, positions: [1, 2, 3] } },
    });
    await remountBackupSection();
    await byId("backup-key-create").waitForDisplayed({ timeout: 20_000 });
    await clickCentered(byId("backup-key-create"));
    await byId("backup-key-phrase").waitForDisplayed({ timeout: 20_000 });
    await clickCentered(byId("backup-key-wrote-phrase"));
    await byId("backup-key-answer-1").waitForDisplayed({ timeout: 15_000 });
    await byId("backup-key-answer-1").setValue("word1");
    await byId("backup-key-answer-2").setValue("word2");
    await byId("backup-key-answer-3").setValue("word3");
    await stubIpc(
      {
        backup_key_status_remote: { value: "ready" },
        list_encrypted_backups_remote: { value: { versions: [version], unreadable: 0 } },
        confirm_backup_key_remote: { value: null },
        run_encrypted_backup_remote: {
          value: { new_blobs: 1, unchanged: false, skipped_attachments: 0, skipped_reasons: [] },
        },
        restore_encrypted_backup_remote: { value: prepared },
      },
      true,
    );
    await clickCentered(byId("backup-key-confirm-submit"));
    await byId("backup-key-ready").waitForDisplayed({ timeout: 20_000 });
    await byId("backup-version-row").waitForDisplayed({ timeout: 20_000 });
    await clickCentered(byId("backup-now"));
    await waitForText(
      byId("backup-report"),
      (text) => text === "Backup complete — new encrypted data stored.",
      "o backup remoto deveria mostrar o relatório",
    );
    await clickCentered(byId("backup-version-restore"));
    await byId("backup-restore-confirm").waitForDisplayed({ timeout: 15_000 });
    writePendingRestoreMarker();
    await clickCentered(byId("backup-restore-confirm-submit"));
    await byId("backup-restart-prompt").waitForDisplayed({ timeout: 20_000 });
    const calls = await ipcCalls();
    const byName = (name) => calls.filter((call) => call.command === name);
    expect(byName("begin_backup_key_remote")).toHaveLength(1);
    expect(byName("confirm_backup_key_remote")[0].body).toEqual({
      answers: ["word1", "word2", "word3"],
    });
    expect(byName("run_encrypted_backup_remote")).toHaveLength(1);
    expect(byName("run_encrypted_backup_remote")[0].body.storeDir).toBeUndefined();
    expect(byName("list_encrypted_backups_remote").length).toBeGreaterThan(0);
    expect(byName("restore_encrypted_backup_remote")).toHaveLength(1);
    expect(byName("restore_encrypted_backup_remote")[0].body).toEqual({ id: REMOTE_VERSION_ID });
  });

  it("remoto: erros de frase usam os textos remotos (unreadable, backup missing e frase errada)", async () => {
    cleanBackupFixtureForRemote();
    writeRemoteBackupConfig();
    await stubIpc({
      backup_key_status_remote: { value: "must_type_phrase" },
      restore_backup_key_remote: {
        error: { code: "BACKUP_KEY_REMOTE_UNREADABLE", message: "unreadable" },
      },
    });
    await remountBackupSection();
    await byId("backup-key-restore-phrase").waitForDisplayed({ timeout: 20_000 });
    await byId("backup-key-restore-phrase").setValue("abandon");
    await clickCentered(byId("backup-key-restore-submit"));
    await waitForText(
      byId("backup-key-error"),
      (text) =>
        text ===
        "Anchor could not check the backups stored on the Anchor service, so nothing was saved. This does not say whether your recovery phrase is right. You can try again later.",
      "REMOTE_UNREADABLE deveria usar o texto decidido em 2026-12-21",
    );
    expect(await byId("backup-key-restore-phrase").getValue()).toBe("");

    await stubIpc(
      {
        backup_key_status_remote: { value: "must_type_phrase" },
        restore_backup_key_remote: {
          error: { code: "BACKUP_KEY_REMOTE_BACKUP_MISSING", message: "missing" },
        },
      },
      true,
    );
    await byId("backup-key-restore-phrase").setValue("abandon");
    await clickCentered(byId("backup-key-restore-submit"));
    await waitForText(
      byId("backup-key-error"),
      (text) =>
        text ===
        "The Anchor service lists a backup that it could not return, so Anchor cannot check your recovery phrase against it. Nothing was saved. You can try again later.",
      "REMOTE_BACKUP_MISSING deveria usar o segundo texto decidido",
    );

    await stubIpc(
      {
        backup_key_status_remote: { value: "must_type_phrase" },
        restore_backup_key_remote: {
          error: { code: "BACKUP_KEY_WRONG_PHRASE", message: "wrong" },
        },
      },
      true,
    );
    await byId("backup-key-restore-phrase").setValue("abandon");
    await clickCentered(byId("backup-key-restore-submit"));
    await waitForText(
      byId("backup-key-error"),
      (text) => text === "That recovery phrase does not open the backups in your Anchor account.",
      "frase errada no remoto não pode dizer folder",
    );
    expect(await byId("backup-key-restore-phrase").getValue()).toBe("abandon");

    await stubIpc(
      {
        backup_key_status_remote: { value: "ready" },
        list_encrypted_backups_remote: { value: { versions: [], unreadable: 0 } },
        restore_backup_key_remote: { value: null },
      },
      true,
    );
    await clickCentered(byId("backup-key-restore-submit"));
    await byId("backup-key-ready").waitForDisplayed({ timeout: 20_000 });
    const calls = (await ipcCalls()).filter(
      (call) => call.command === "restore_backup_key_remote",
    );
    expect(calls.length).toBeGreaterThanOrEqual(4);
    expect(calls.every((call) => call.body.phrase === "abandon")).toBe(true);
  });

  it("remoto: erros do serviço usam os textos aprovados de cota e acesso", async () => {
    cleanBackupFixtureForRemote();
    writeRemoteBackupConfig();
    await stubIpc({
      backup_key_status_remote: { value: "ready" },
      list_encrypted_backups_remote: { value: { versions: [], unreadable: 0 } },
      run_encrypted_backup_remote: {
        error: { code: "BACKUP_STORE_QUOTA_EXCEEDED", message: "quota" },
      },
    });
    await remountBackupSection();
    await byId("backup-now").waitForDisplayed({ timeout: 20_000 });
    await clickCentered(byId("backup-now"));
    await waitForText(
      byId("backup-key-error"),
      (text) =>
        text ===
        "The backup did not fit in the Anchor backup service storage quota. Nothing was deleted.",
      "cota cheia deveria mostrar o texto aprovado",
    );
    await stubIpc(
      {
        backup_key_status_remote: { value: "ready" },
        list_encrypted_backups_remote: { value: { versions: [], unreadable: 0 } },
        run_encrypted_backup_remote: {
          error: { code: "BACKUP_STORE_ACCESS_DENIED", message: "denied" },
        },
      },
      true,
    );
    await clickCentered(byId("backup-now"));
    await waitForText(
      byId("backup-key-error"),
      (text) =>
        text ===
        "The Anchor backup service refused access for this account. The account may not be able to save backups, or the connection may need attention.",
      "acesso recusado deveria mostrar o texto aprovado",
    );
  });

  it("remoto: pasta local fica bloqueada e desconectar limpa a config (aviso quando não revogou)", async () => {
    cleanBackupFixtureForRemote();
    writeRemoteBackupConfig();
    await stubIpc({
      backup_key_status_remote: { value: "ready" },
      list_encrypted_backups_remote: { value: { versions: [], unreadable: 0 } },
      save_backup_folder: { value: null },
    });
    await remountBackupSection();
    await byId("backup-remote-account-id").waitForDisplayed({ timeout: 20_000 });
    expect(await byId("backup-destination-local").isEnabled()).toBe(false);
    expect(await textOf(byId("backup-local-needs-disconnect"))).toBe(
      "Disconnect the Anchor backup service before choosing a local backup folder.",
    );
    expect((await ipcCalls()).some((call) => call.command === "save_backup_folder")).toBe(false);

    await clickCentered(byId("backup-remote-disconnect"));
    await byId("backup-remote-disconnect-confirm").waitForDisplayed({ timeout: 15_000 });
    expect(await textOf(byId("backup-remote-disconnect-confirm"))).toContain(
      "Disconnect the Anchor backup service? This removes the connection from this computer; backups already on the service are not deleted.",
    );
    await clickCentered(byId("backup-remote-disconnect-cancel"));
    expect(await byId("backup-remote-disconnect-confirm").isExisting()).toBe(false);
    expect(fs.existsSync(backupConfigPath())).toBe(true);

    // Desconexão real (sem credencial no keyring descartável, não fala com o portal): apaga a
    // config e volta ao botão de conectar; nada foi revogado para avisar.
    await clickCentered(byId("backup-remote-disconnect"));
    await byId("backup-remote-disconnect-submit").waitForDisplayed({ timeout: 15_000 });
    await clickCentered(byId("backup-remote-disconnect-submit"));
    await byId("backup-remote-connect-button").waitForDisplayed({ timeout: 20_000 });
    expect(fs.existsSync(backupConfigPath())).toBe(false);
    expect(await byId("backup-disconnect-notice").isExisting()).toBe(false);

    // Aviso de desconexão sem revogação no portal (stub): a tela diz que o sign-in fica ativo.
    writeRemoteBackupConfig();
    await stubIpc({
      backup_key_status_remote: { value: "ready" },
      list_encrypted_backups_remote: { value: { versions: [], unreadable: 0 } },
      disconnect_backup_account: { value: { revoked: false } },
    });
    await remountBackupSection();
    await byId("backup-remote-account-id").waitForDisplayed({ timeout: 20_000 });
    await clickCentered(byId("backup-remote-disconnect"));
    await byId("backup-remote-disconnect-submit").waitForDisplayed({ timeout: 15_000 });
    await clickCentered(byId("backup-remote-disconnect-submit"));
    await waitForText(
      byId("backup-disconnect-notice"),
      (text) =>
        text ===
        "Anchor could not tell the backup service to cancel this sign-in. It stays active there until it expires by disuse.",
      "a desconexão sem revogação deveria mostrar o aviso aprovado",
    );
  });

  // P44 (k1): a lista travada por arquivos marcados como mais novos que a chave deste computador.
  it("remoto: lista travada por arquivo mais novo mostra o aviso com a quantidade e desabilita Back up now", async () => {
    await openRemoteBackup(blockedRemote());
    await waitForText(
      byId("backup-foreign-warning"),
      (text) => text === FOREIGN_WARNING_REMOTE,
      "o aviso remoto deveria aparecer com 2 arquivos",
    );
    expect(await byId("backup-now").isEnabled()).toBe(false);
    expect(await textOf(byId("backup-key-error"))).toBe(FOREIGN_LIST_ERROR_REMOTE);
  });

  it("remoto: cancelar a confirmação não ignora nada", async () => {
    await openRemoteBackup(blockedRemote());
    await openIgnoreConfirmation();
    await waitForText(
      byId("backup-foreign-confirm-text"),
      (text) => text === "Ignore 2 file(s)? Nothing is deleted, but you cannot undo this in Anchor.",
      "a confirmação deveria dizer quantos arquivos e que não há desfazer",
    );
    await clickCentered(byId("backup-foreign-cancel"));
    await byId("backup-foreign-ignore").waitForDisplayed({ timeout: 10_000 });
    expect(await byId("backup-foreign-confirm").isExisting()).toBe(false);
    const calls = (await ipcCalls()).map((call) => call.command);
    expect(calls).not.toContain("ignore_foreign_encrypted_backups_remote");
  });

  it("remoto: ignora exatamente os arquivos mostrados, mesmo com um novo na releitura, e a lista volta", async () => {
    await openRemoteBackup(blockedRemote());
    await openIgnoreConfirmation();
    await stubIpc(
      blockedRemote({
        list_foreign_encrypted_backups_remote: { value: [...FOREIGN_FILES, FOREIGN_LATE_FILE] },
      }),
      true,
    );
    await clickCentered(byId("backup-key-refresh"));
    await browser.waitUntil(
      async () => (await byId("backup-foreign").getAttribute("data-files")) === "3",
      { timeout: 10_000, timeoutMsg: "a releitura deveria trazer o 3º arquivo" },
    );
    expect(await textOf(byId("backup-foreign-confirm-text"))).toContain("Ignore 2 file(s)?");
    // Ignorados os 2 mostrados, o 3º segue travando, como no backend.
    await stubIpc(
      blockedRemote({
        list_foreign_encrypted_backups_remote: { value: [FOREIGN_LATE_FILE] },
        ignore_foreign_encrypted_backups_remote: { value: { ignored: 2, blocking: 1 } },
      }),
      true,
    );
    await clickCentered(byId("backup-foreign-confirm-submit"));
    await waitForText(
      byId("backup-foreign-warning"),
      (text) => text.startsWith("Anchor found 1 file(s)"),
      "o 3º arquivo deveria continuar no aviso",
    );
    await openIgnoreConfirmation();
    await stubIpc(
      blockedRemote({
        list_encrypted_backups_remote: { value: ONE_VERSION },
        ignore_foreign_encrypted_backups_remote: { value: { ignored: 1, blocking: 0 } },
      }),
      true,
    );
    await clickCentered(byId("backup-foreign-confirm-submit"));
    await byId("backup-version-row").waitForDisplayed({ timeout: 20_000 });
    const ignored = (await ipcCalls()).filter(
      (call) => call.command === "ignore_foreign_encrypted_backups_remote",
    );
    expect(ignored.map((call) => call.body)).toEqual([
      { files: FOREIGN_FILES },
      { files: [FOREIGN_LATE_FILE] },
    ]);
    // Com a lista de volta, nada mais lê os arquivos (a leitura ocuparia o portão do backup).
    await browser.pause(800);
    const commands = (await ipcCalls()).map((call) => call.command);
    const afterIgnore = commands.slice(commands.lastIndexOf("ignore_foreign_encrypted_backups_remote"));
    expect(afterIgnore).toContain("list_encrypted_backups_remote");
    expect(afterIgnore).not.toContain("list_foreign_encrypted_backups_remote");
    expect(await byId("backup-foreign").isExisting()).toBe(false);
    await byId("backup-now").waitForEnabled({ timeout: 10_000 });
    expect(await byId("backup-key-error").isExisting()).toBe(false);
  });

  it("remoto: ignorar e ainda sobrar arquivo mostra quantos foram ignorados e quantos bloqueiam", async () => {
    await openRemoteBackup(blockedRemote());
    await openIgnoreConfirmation();
    await stubIpc(
      blockedRemote({
        list_foreign_encrypted_backups_remote: { value: [FOREIGN_LATE_FILE] },
        ignore_foreign_encrypted_backups_remote: { value: { ignored: 2, blocking: 1 } },
      }),
      true,
    );
    await clickCentered(byId("backup-foreign-confirm-submit"));
    await waitForText(
      byId("backup-foreign-notice"),
      (text) => text === "Ignored 2 file(s). 1 file(s) still block backup and restore.",
      "o aviso deveria dizer quantos foram ignorados e quantos ainda bloqueiam",
    );
    await waitForText(
      byId("backup-foreign-warning"),
      (text) => text.startsWith("Anchor found 1 file(s)"),
      "o painel deveria ser relido com o arquivo que restou",
    );
    expect(await byId("backup-now").isEnabled()).toBe(false);
  });

  it("remoto: a contagem de bloqueio do aviso acompanha a releitura do painel", async () => {
    await openRemoteBackup(blockedRemote());
    await openIgnoreConfirmation();
    await stubIpc(
      blockedRemote({
        list_foreign_encrypted_backups_remote: {
          value: [FOREIGN_LATE_FILE, ...FOREIGN_FILES],
        },
        ignore_foreign_encrypted_backups_remote: { value: { ignored: 2, blocking: 1 } },
      }),
      true,
    );
    await clickCentered(byId("backup-foreign-confirm-submit"));
    await waitForText(
      byId("backup-foreign-warning"),
      (text) => text.startsWith("Anchor found 3 file(s)"),
      "o painel deveria mostrar os 3 arquivos da releitura",
    );
    await waitForText(
      byId("backup-foreign-notice"),
      (text) => text === "Ignored 2 file(s). 3 file(s) still block backup and restore.",
      "o aviso deveria acompanhar a contagem atual do painel",
    );
  });

  it("remoto: ignorar todos mostra o aviso de ignorados e o painel some", async () => {
    await openRemoteBackup(blockedRemote());
    await openIgnoreConfirmation();
    await stubIpc(
      blockedRemote({
        list_encrypted_backups_remote: { value: ONE_VERSION },
        ignore_foreign_encrypted_backups_remote: { value: { ignored: 2, blocking: 0 } },
      }),
      true,
    );
    await clickCentered(byId("backup-foreign-confirm-submit"));
    await waitForText(
      byId("backup-foreign-notice"),
      (text) => text === "Ignored 2 file(s).",
      "o aviso deveria dizer quantos foram ignorados",
    );
    await waitForGone("backup-foreign");
  });

  it("remoto: desconectar a conta limpa o aviso de ignorados", async () => {
    const accountConfig = (account) => ({
      value: { type: "remote", account_id: account },
    });
    const stubs = (config, extra = {}) => ({
      ...blockedRemote(extra),
      get_backup_config: config,
      disconnect_backup_account: { value: { revoked: true } },
    });
    await openRemoteBackup(stubs(accountConfig(REMOTE_ACCOUNT)));
    await openIgnoreConfirmation();
    await stubIpc(
      stubs(accountConfig(REMOTE_ACCOUNT), {
        list_foreign_encrypted_backups_remote: { value: [FOREIGN_LATE_FILE] },
        ignore_foreign_encrypted_backups_remote: { value: { ignored: 2, blocking: 1 } },
      }),
      true,
    );
    await clickCentered(byId("backup-foreign-confirm-submit"));
    await waitForText(
      byId("backup-foreign-notice"),
      (text) => text === "Ignored 2 file(s). 1 file(s) still block backup and restore.",
      "o aviso deveria aparecer antes de desconectar",
    );
    await stubIpc(stubs({ value: null }), true);
    await clickCentered(byId("backup-remote-disconnect"));
    await byId("backup-remote-disconnect-submit").waitForDisplayed({ timeout: 15_000 });
    await clickCentered(byId("backup-remote-disconnect-submit"));
    await byId("backup-remote-connect-button").waitForDisplayed({ timeout: 20_000 });
    expect(await byId("backup-foreign-notice").isExisting()).toBe(false);
  });

  it("remoto: erro ao ignorar aparece na tela e a lista é relida", async () => {
    await openRemoteBackup(
      blockedRemote({
        ignore_foreign_encrypted_backups_remote: { error: { code: "BACKUP_BUSY", message: "busy" } },
      }),
    );
    await openIgnoreConfirmation();
    const countOf = async (name) => (await ipcCalls()).filter((call) => call.command === name).length;
    const listsBefore = await countOf("list_encrypted_backups_remote");
    await clickCentered(byId("backup-foreign-confirm-submit"));
    await waitForText(
      byId("backup-key-error"),
      (text) => text === "Another backup or restore is already running. Wait for it to finish and try again.",
      "o erro do ignorar deveria aparecer",
    );
    await browser.waitUntil(async () => (await countOf("list_encrypted_backups_remote")) > listsBefore, {
      timeout: 10_000,
      timeoutMsg: "a lista deveria ser relida depois do erro",
    });
    await byId("backup-foreign-ignore").waitForDisplayed({ timeout: 10_000 });
  });

  it("remoto: falha ao consultar os arquivos mostra o motivo, sem botão de ignorar", async () => {
    await openRemoteBackup(
      blockedRemote({
        list_foreign_encrypted_backups_remote: {
          error: { code: "BACKUP_STATE_UNREADABLE", message: "unreadable" },
        },
      }),
    );
    await waitForText(
      byId("backup-foreign-error"),
      (text) => text === "Anchor could not read its backup state file.",
      "o erro da consulta deveria aparecer no painel",
    );
    expect(await byId("backup-foreign-ignore").isExisting()).toBe(false);
  });

  it("remoto: outro erro de lista não mostra o painel nem trava o Back up now", async () => {
    await openRemoteBackup(
      blockedRemote({
        list_encrypted_backups_remote: {
          error: { code: "BACKUP_STORE_SERVICE_UNAVAILABLE", message: "down" },
        },
      }),
    );
    await waitForText(
      byId("backup-key-error"),
      (text) => text === "The Anchor backup service is not available right now. Try again later.",
      "o erro de serviço deveria aparecer",
    );
    expect(await byId("backup-foreign").isExisting()).toBe(false);
    expect(await byId("backup-now").isEnabled()).toBe(true);
    const calls = (await ipcCalls()).map((call) => call.command);
    expect(calls).not.toContain("list_foreign_encrypted_backups_remote");
  });

  it("remoto: backup recusado por arquivo novo relê a lista e troca o erro pelo aviso", async () => {
    const versions = { value: { versions: [], unreadable: 0 } };
    await openRemoteBackup(
      blockedRemote({
        list_encrypted_backups_remote: {
          sequence: [versions, { error: FOREIGN_LIST_FAILURE }],
        },
        run_encrypted_backup_remote: {
          error: { code: "BACKUP_STORE_STATE_MISMATCH", message: "mismatch" },
        },
      }),
    );
    await byId("backup-empty").waitForDisplayed({ timeout: 20_000 });
    await clickCentered(byId("backup-now"));
    await byId("backup-foreign-warning").waitForDisplayed({ timeout: 20_000 });
    await waitForText(
      byId("backup-key-error"),
      (text) => text === FOREIGN_LIST_ERROR_REMOTE,
      "o erro que manda conferir a pasta não deveria ficar ao lado do aviso",
    );
  });

  it("remoto: Check service again mantém o painel e o botão de ignorar", async () => {
    await openRemoteBackup(blockedRemote());
    await byId("backup-foreign-ignore").waitForDisplayed({ timeout: 20_000 });
    const listsBefore = await countCalls("list_encrypted_backups_remote");
    await clickCentered(byId("backup-key-refresh"));
    await browser.waitUntil(async () => (await countCalls("list_encrypted_backups_remote")) > listsBefore, {
      timeout: 10_000,
      timeoutMsg: "a lista deveria ser relida",
    });
    // as releituras terminam bem antes disto (cada comando simulado leva 150 ms)
    await browser.pause(1500);
    expect(await byId("backup-foreign-error").isExisting()).toBe(false);
    expect(await byId("backup-foreign-ignore").isExisting()).toBe(true);
    expect(await byId("backup-now").isEnabled()).toBe(false);
    expect(await textOf(byId("backup-key-error"))).toBe(FOREIGN_LIST_ERROR_REMOTE);
  });

  it("remoto: lista respondendo ocupado não desfaz o aviso", async () => {
    await openRemoteBackup(
      blockedRemote({
        list_encrypted_backups_remote: {
          gate: true,
          delayMs: 150,
          sequence: [
            { error: FOREIGN_LIST_FAILURE },
            { error: { code: "BACKUP_ACCOUNT_BUSY", message: "busy" } },
          ],
        },
      }),
    );
    await byId("backup-foreign-ignore").waitForDisplayed({ timeout: 20_000 });
    await clickCentered(byId("backup-key-refresh"));
    await waitForText(
      byId("backup-key-error"),
      (text) => text === "Another backup account action is already running. Wait for it to finish and try again.",
      "o erro de ocupado deveria aparecer",
    );
    expect(await byId("backup-foreign").isExisting()).toBe(true);
    expect(await byId("backup-now").isEnabled()).toBe(false);
  });

  it("remoto: outro erro depois do aviso tira o painel", async () => {
    await openRemoteBackup(
      blockedRemote({
        list_encrypted_backups_remote: {
          gate: true,
          delayMs: 150,
          sequence: [
            { error: FOREIGN_LIST_FAILURE },
            { error: { code: "BACKUP_STORE_SERVICE_UNAVAILABLE", message: "down" } },
          ],
        },
      }),
    );
    await byId("backup-foreign-ignore").waitForDisplayed({ timeout: 20_000 });
    await clickCentered(byId("backup-key-refresh"));
    await waitForText(
      byId("backup-key-error"),
      (text) => text === "The Anchor backup service is not available right now. Try again later.",
      "o erro de serviço deveria aparecer",
    );
    expect(await byId("backup-foreign").isExisting()).toBe(false);
    expect(await byId("backup-now").isEnabled()).toBe(true);
  });

  it("remoto: restauração recusada por arquivo novo fecha a confirmação e abre o aviso", async () => {
    await openRemoteBackup(
      blockedRemote({
        list_encrypted_backups_remote: {
          gate: true,
          delayMs: 150,
          sequence: [{ value: ONE_VERSION }, { error: FOREIGN_LIST_FAILURE }],
        },
        restore_encrypted_backup_remote: { gate: true, delayMs: 150, error: FOREIGN_LIST_FAILURE },
      }),
    );
    await byId("backup-version-row").waitForDisplayed({ timeout: 20_000 });
    await clickCentered(byId("backup-version-restore"));
    await byId("backup-restore-confirm-submit").waitForDisplayed({ timeout: 10_000 });
    await clickCentered(byId("backup-restore-confirm-submit"));
    await byId("backup-foreign-warning").waitForDisplayed({ timeout: 20_000 });
    expect(await byId("backup-restore-confirm").isExisting()).toBe(false);
    expect(await textOf(byId("backup-key-error"))).toBe(FOREIGN_LIST_ERROR_REMOTE);
  });

  it("remoto: com a confirmação de restauração aberta, a lista travada desabilita o restaurar", async () => {
    await openRemoteBackup(
      blockedRemote({
        list_encrypted_backups_remote: {
          gate: true,
          delayMs: 150,
          sequence: [{ value: ONE_VERSION }, { error: FOREIGN_LIST_FAILURE }],
        },
      }),
    );
    await byId("backup-version-row").waitForDisplayed({ timeout: 20_000 });
    await clickCentered(byId("backup-version-restore"));
    await byId("backup-restore-confirm-submit").waitForDisplayed({ timeout: 10_000 });
    await clickCentered(byId("backup-key-refresh"));
    await byId("backup-foreign-warning").waitForDisplayed({ timeout: 20_000 });
    expect(await byId("backup-restore-confirm-submit").isEnabled()).toBe(false);
    expect(await byId("backup-restore-cancel").isEnabled()).toBe(true);
  });

  it("remoto: enquanto ignora, o ignorar e o Check service again ficam desabilitados", async () => {
    await openRemoteBackup(
      blockedRemote({ ignore_foreign_encrypted_backups_remote: { pending: true } }),
    );
    await openIgnoreConfirmation();
    await clickCentered(byId("backup-foreign-confirm-submit"));
    await byId("backup-key-refresh").waitForEnabled({ reverse: true, timeout: 10_000 });
    expect(await byId("backup-foreign-confirm-submit").isEnabled()).toBe(false);
    expect(await byId("backup-foreign-cancel").isEnabled()).toBe(false);
  });

  it("remoto: voltar à janela mantém o aviso e a confirmação", async () => {
    await openRemoteBackup(blockedRemote());
    await openIgnoreConfirmation();
    const listsBefore = await countCalls("list_encrypted_backups_remote");
    await browser.execute(() => window.dispatchEvent(new Event("visibilitychange")));
    await browser.waitUntil(async () => (await countCalls("list_encrypted_backups_remote")) > listsBefore, {
      timeout: 10_000,
      timeoutMsg: "a lista deveria ser relida ao voltar à janela",
    });
    await browser.pause(1500);
    expect(await byId("backup-foreign-confirm").isExisting()).toBe(true);
    expect(await byId("backup-foreign-error").isExisting()).toBe(false);
    expect(await byId("backup-now").isEnabled()).toBe(false);
    expect(await textOf(byId("backup-key-error"))).toBe(FOREIGN_LIST_ERROR_REMOTE);
  });

  it("remoto: sair da seção e voltar traz o aviso de novo", async () => {
    await openRemoteBackup(blockedRemote());
    await byId("backup-foreign-ignore").waitForDisplayed({ timeout: 20_000 });
    await openSettingsSection("Modules");
    await waitForGone("backup-key-section");
    await openSettingsSection("Backup");
    await byId("backup-foreign-ignore").waitForDisplayed({ timeout: 20_000 });
    expect(await byId("backup-now").isEnabled()).toBe(false);
  });

  it("remoto: com uma releitura em voo, não dá para ignorar nem reler de novo", async () => {
    await openRemoteBackup(
      blockedRemote({
        list_encrypted_backups_remote: {
          gate: true,
          delayMs: 150,
          sequence: [{ error: FOREIGN_LIST_FAILURE }, { error: FOREIGN_LIST_FAILURE, delayMs: 5000 }],
        },
      }),
    );
    await openIgnoreConfirmation();
    await clickCentered(byId("backup-key-refresh"));
    await browser.waitUntil(async () => (await countCalls("list_encrypted_backups_remote")) > 1, {
      timeout: 10_000,
      timeoutMsg: "a lista deveria ser relida",
    });
    expect(await byId("backup-foreign-confirm-submit").isEnabled()).toBe(false);
    expect(await byId("backup-foreign-cancel").isEnabled()).toBe(true);
    expect(await byId("backup-key-refresh").isEnabled()).toBe(false);
    await byId("backup-foreign-confirm-submit").waitForEnabled({ timeout: 20_000 });
  });

  it("remoto: o aviso de uma conta não trava a conta conectada depois", async () => {
    const accountConfig = (account) => ({
      value: { type: "remote", account_id: account },
    });
    const stubs = (config, extra = {}) => ({
      ...blockedRemote(extra),
      get_backup_config: config,
      disconnect_backup_account: { value: { revoked: true } },
      connect_backup_account: { value: null },
    });
    await openRemoteBackup(stubs(accountConfig(REMOTE_ACCOUNT)));
    await byId("backup-foreign-ignore").waitForDisplayed({ timeout: 20_000 });
    await stubIpc(stubs({ value: null }), true);
    await clickCentered(byId("backup-remote-disconnect"));
    await byId("backup-remote-disconnect-submit").waitForDisplayed({ timeout: 15_000 });
    await clickCentered(byId("backup-remote-disconnect-submit"));
    await byId("backup-remote-connect-button").waitForDisplayed({ timeout: 20_000 });
    // A 1ª leitura da outra conta responde "ocupado", que não diz nada sobre a loja dela.
    await stubIpc(
      stubs(accountConfig("outra-conta"), {
        list_encrypted_backups_remote: { error: { code: "BACKUP_ACCOUNT_BUSY", message: "busy" } },
      }),
      true,
    );
    await clickCentered(byId("backup-remote-connect-button"));
    await waitForText(
      byId("backup-key-error"),
      (text) => text === "Another backup account action is already running. Wait for it to finish and try again.",
      "o erro de ocupado da outra conta deveria aparecer",
    );
    expect(await byId("backup-foreign").isExisting()).toBe(false);
    await byId("backup-now").waitForEnabled({ timeout: 10_000 });
  });

  it("remoto: voltar à janela durante o ignorar não derruba a seção", async () => {
    await openRemoteBackup(
      blockedRemote({
        ignore_foreign_encrypted_backups_remote: {
          gate: true,
          delayMs: 3000,
          value: { ignored: 2, blocking: 0 },
        },
      }),
    );
    await openIgnoreConfirmation();
    await clickCentered(byId("backup-foreign-confirm-submit"));
    await browser.execute(() => window.dispatchEvent(new Event("visibilitychange")));
    await browser.pause(1000);
    expect(await byId("backup-foreign-confirm").isExisting()).toBe(true);
    expect(await byId("backup-key-error").isExisting()).toBe(true);
    expect(await textOf(byId("backup-key-error"))).toBe(FOREIGN_LIST_ERROR_REMOTE);
  });

  it("remoto: chaveiro que falha só na lista não vira um laço de releituras", async () => {
    await openRemoteBackup(
      blockedRemote({
        list_encrypted_backups_remote: {
          error: { code: "BACKUP_KEY_KEYRING_UNAVAILABLE", message: "keyring" },
        },
      }),
    );
    await browser.waitUntil(async () => (await countCalls("list_encrypted_backups_remote")) > 0, {
      timeout: 10_000,
      timeoutMsg: "a lista deveria ser lida",
    });
    await browser.pause(2000);
    // a 1ª leitura e a releitura que vem com o status relido
    expect(await countCalls("list_encrypted_backups_remote")).toBeLessThanOrEqual(2);
    expect(await countCalls("backup_key_status_remote")).toBeLessThanOrEqual(2);
  });

  // P44 bu3: contador e Cancelar. `remote_backup_progress` e `cancel_remote_backup` não tomam o
  // portão da conta (`gate: false`).
  const running = (kind, transferred) => ({
    value: { id: 7, kind, transferred, checked: 0, cancelling: false },
    gate: false,
    delayMs: 0,
  });
  const idle = { value: null, gate: false, delayMs: 0 };
  const cancelledLater = { value: { outcome: "cancelled" }, gate: false, delayMs: 1500 };
  const cancelledQuickly = { value: { outcome: "cancelled" }, gate: false, delayMs: 1200 };
  const version = {
    id: REMOTE_VERSION_ID,
    created_at: 1766000000000,
    counter: 1,
    has_database: true,
    is_tip: true,
  };
  const readyStubs = {
    backup_key_status_remote: { value: "ready" },
    list_encrypted_backups_remote: { value: { versions: [version], unreadable: 0 } },
    remote_backup_progress: idle,
  };
  const BACKUP_CANCELLED_TEXT =
    "Backup cancelled. No new version was saved. Files already uploaded may still use storage space on the service.";
  const RESTORE_CANCELLED_TEXT = "Restore cancelled. Nothing on this computer was changed.";
  const PHRASE_CHECK_CANCELLED_TEXT =
    "Recovery phrase check cancelled. The key was not saved.";
  const SERVICE_CHECK_CANCELLED_TEXT =
    "Backup service check cancelled. Nothing was changed.";
  const phraseProgress = (checked, cancelling = false) => ({
    value: { id: 7, kind: "phrase_check", transferred: 0, checked, cancelling },
    gate: false,
    delayMs: 0,
  });
  const serviceCheckProgress = (cancelling = false) => ({
    value: { id: 7, kind: "service_check", transferred: 0, checked: 0, cancelling },
    gate: false,
    delayMs: 0,
  });

  async function seeProgress(text, button) {
    await byId("backup-remote-progress").waitForDisplayed({ timeout: 20_000 });
    await waitForText(byId("backup-remote-progress"), (got) => got === text, `o contador deveria dizer "${text}"`);
    await waitForText(byId("backup-remote-cancel"), (got) => got === button, `o botão deveria ser "${button}"`);
  }

  async function cancelAndRead(notice) {
    await clickCentered(byId("backup-remote-cancel"));
    await waitForText(byId("backup-remote-cancel"), (got) => got === "Cancelling...", "o botão deveria mudar");
    expect(await byId("backup-remote-cancel").isEnabled()).toBe(false);
    await byId("backup-remote-notice").waitForDisplayed({ timeout: 20_000 });
    await waitForText(byId("backup-remote-notice"), (got) => got === notice, "texto do cancelamento");
    const calls = await ipcCalls();
    expect(calls.filter((call) => call.command === "cancel_remote_backup")[0].body).toEqual({ id: 7 });
  }

  async function cancelAndExpectNotice(notice) {
    await clickCentered(byId("backup-remote-cancel"));
    await waitForText(byId("backup-remote-cancel"), (got) => got === "Cancelling...", "o botão deveria mudar");
    expect(await byId("backup-remote-cancel").isEnabled()).toBe(false);
    await byId("backup-remote-notice").waitForDisplayed({ timeout: 20_000 });
    expect(await textOf(byId("backup-remote-notice"))).toBe(notice);
    const calls = await ipcCalls();
    expect(calls.filter((call) => call.command === "cancel_remote_backup")[0].body).toEqual({ id: 7 });
  }

  it("remoto: o envio mostra o contador e Cancel backup, e cancelar mostra o texto do envio", async () => {
    await openRemoteBackup(readyStubs);
    await byId("backup-now").waitForDisplayed({ timeout: 20_000 });
    await stubIpc(
      {
        ...readyStubs,
        run_encrypted_backup_remote: { error: { code: "BACKUP_CANCELLED", message: "x" }, delayMs: 6000 },
        remote_backup_progress: running("backup", 37),
        cancel_remote_backup: cancelledLater,
      },
      true,
    );
    await clickCentered(byId("backup-now"));

    await seeProgress("37 files uploaded so far.", "Cancel backup");
    await cancelAndRead(BACKUP_CANCELLED_TEXT);
    // o próprio envio ainda responde (aos 6 s), com o erro de cancelado: não vira erro na tela
    await browser.pause(7000);
    await waitForText(byId("backup-now"), (got) => got === "Back up now", "o envio deveria ter respondido");
    expect(await textOf(byId("backup-remote-notice"))).toBe(BACKUP_CANCELLED_TEXT);
    expect(await byId("backup-key-error").isExisting()).toBe(false);
  });

  it("remoto: um envio cancelado depois de um que terminou não deixa o relatório antigo", async () => {
    await openRemoteBackup(readyStubs);
    await byId("backup-now").waitForDisplayed({ timeout: 20_000 });
    await stubIpc(
      {
        ...readyStubs,
        run_encrypted_backup_remote: {
          sequence: [
            { value: { unchanged: false, skipped_attachments: 0, skipped_reasons: [] } },
            { error: { code: "BACKUP_CANCELLED", message: "x" } },
          ],
        },
      },
      true,
    );
    await clickCentered(byId("backup-now"));
    await byId("backup-report").waitForDisplayed({ timeout: 20_000 });
    await byId("backup-now").waitForEnabled({ timeout: 10_000 });
    await clickCentered(byId("backup-now"));

    await byId("backup-remote-notice").waitForDisplayed({ timeout: 20_000 });
    expect(await byId("backup-report").isExisting()).toBe(false);
  });

  // Os comandos com o portão da conta, como os reais: o envio (ou a restauração) o segura por 4 s
  // e, quando responde, o progresso passa a `null`. A lista é lenta de propósito: uma releitura
  // solta dela ainda precisa segurar o portão quando a tela vê o progresso em `null`, até 1 s
  // depois da resposta.
  const preparedRestore = {
    id: REMOTE_VERSION_ID,
    created_at: 1766000000000,
    counter: 1,
    files: 2,
    skipped_attachments: 0,
  };
  const gatedRun = (kind) =>
    blockedRemote({
      ...readyStubs,
      backup_key_status_remote: { value: "ready", delayMs: 300 },
      list_encrypted_backups_remote: { value: { versions: [version], unreadable: 0 }, delayMs: 2500 },
      ...(kind === "restore"
        ? { restore_encrypted_backup_remote: { value: preparedRestore, delayMs: 4000 } }
        : {
            run_encrypted_backup_remote: {
              value: { unchanged: false, skipped_attachments: 0, skipped_reasons: [] },
              delayMs: 4000,
            },
          }),
      remote_backup_progress: running(kind, 37),
    });

  async function startGatedRun(kind) {
    await openRemoteBackup(readyStubs);
    if (kind === "restore") {
      await byId("backup-version-restore").waitForDisplayed({ timeout: 20_000 });
    } else {
      await byId("backup-now").waitForEnabled({ timeout: 20_000 });
    }
    await stubIpc(gatedRun(kind), true);
    if (kind === "restore") {
      await clickCentered(byId("backup-version-restore"));
      await byId("backup-restore-confirm-submit").waitForDisplayed({ timeout: 15_000 });
      await clickCentered(byId("backup-restore-confirm-submit"));
    } else {
      await clickCentered(byId("backup-now"));
    }
    await browser.execute((nothing) => {
      setTimeout(() => {
        window.__anchorIpcStubs.remote_backup_progress = nothing;
      }, 4000);
    }, idle);
    await byId("backup-remote-progress").waitForDisplayed({ timeout: 10_000 });
  }

  it("remoto: um envio que termina bem não acaba em conta ocupada", async () => {
    await startGatedRun("backup");

    await byId("backup-report").waitForDisplayed({ timeout: 20_000 });
    await browser.pause(3000);
    expect(await byId("backup-key-error").isExisting()).toBe(false);
    expect(await byId("backup-report").isExisting()).toBe(true);
    await byId("backup-now").waitForEnabled({ timeout: 10_000 });
  });

  it("remoto: sair e voltar no meio de um envio e deixar terminar não prende a tela", async () => {
    await startGatedRun("backup");
    await remountBackupSection();
    await byId("backup-remote-progress").waitForDisplayed({ timeout: 10_000 });

    await waitForGone("backup-remote-progress");
    await browser.pause(3000);
    expect(await byId("backup-key-error").isExisting()).toBe(false);
    await byId("backup-now").waitForEnabled({ timeout: 10_000 });
  });

  it("remoto: uma restauração que termina bem não acaba em conta ocupada", async () => {
    await startGatedRun("restore");

    await byId("backup-now").waitForEnabled({ timeout: 20_000 });
    await browser.pause(3000);
    expect(await byId("backup-key-error").isExisting()).toBe(false);
    expect(await byId("backup-restore-confirm").isExisting()).toBe(false);
    await byId("backup-now").waitForEnabled({ timeout: 10_000 });
  });

  it("remoto: sair e voltar no meio de uma restauração e deixar terminar não prende a tela", async () => {
    await startGatedRun("restore");
    await remountBackupSection();
    await byId("backup-remote-progress").waitForDisplayed({ timeout: 10_000 });

    await waitForGone("backup-remote-progress");
    await browser.pause(3000);
    expect(await byId("backup-key-error").isExisting()).toBe(false);
    await byId("backup-now").waitForEnabled({ timeout: 10_000 });
  });

  it("remoto: a restauração mostra o contador e Cancel restore, sem o outro Cancel", async () => {
    await openRemoteBackup(readyStubs);
    await byId("backup-version-restore").waitForDisplayed({ timeout: 20_000 });
    await clickCentered(byId("backup-version-restore"));
    await byId("backup-restore-confirm").waitForDisplayed({ timeout: 15_000 });
    expect(await byId("backup-restore-cancel").isExisting()).toBe(true);
    await stubIpc(
      {
        ...readyStubs,
        restore_encrypted_backup_remote: { error: { code: "BACKUP_CANCELLED", message: "x" }, delayMs: 6000 },
        remote_backup_progress: running("restore", 1),
        cancel_remote_backup: cancelledLater,
      },
      true,
    );
    await clickCentered(byId("backup-restore-confirm-submit"));

    await seeProgress("1 file downloaded so far.", "Cancel restore");
    expect(await byId("backup-restore-cancel").isExisting()).toBe(false);
    await cancelAndRead(RESTORE_CANCELLED_TEXT);
    await browser.pause(7000);
    await waitForText(
      byId("backup-restore-confirm-submit"),
      (got) => got === "Restore and continue",
      "a restauração deveria ter respondido",
    );
    expect(await textOf(byId("backup-remote-notice"))).toBe(RESTORE_CANCELLED_TEXT);
    expect(await byId("backup-key-error").isExisting()).toBe(false);
  });

  it("remoto: voltando à tela no meio de um envio, o contador aparece e cancelar mostra o texto", async () => {
    await openRemoteBackup({
      backup_key_status_remote: { error: { code: "BACKUP_ACCOUNT_BUSY", message: "busy" } },
      list_encrypted_backups_remote: { error: { code: "BACKUP_ACCOUNT_BUSY", message: "busy" } },
      remote_backup_progress: running("backup", 5),
      cancel_remote_backup: cancelledLater,
    });

    await seeProgress("5 files uploaded so far.", "Cancel backup");
    expect(await byId("backup-key-error").isExisting()).toBe(false);
    expect(await byId("backup-now").isExisting()).toBe(false);
    await cancelAndRead(BACKUP_CANCELLED_TEXT);

    // a operação acabou: o contador some e o status é relido, sem a pessoa pedir
    await stubIpc(readyStubs, true);
    await waitForGone("backup-remote-progress");
    await byId("backup-now").waitForDisplayed({ timeout: 20_000 });
    expect(await byId("backup-key-error").isExisting()).toBe(false);
  });

  it("remoto: quem pediu para cancelar e voltou à tela ainda recebe o texto", async () => {
    await openRemoteBackup({
      ...readyStubs,
      remote_backup_progress: {
        value: { id: 7, kind: "backup", transferred: 5, cancelling: true },
        gate: false,
        delayMs: 0,
      },
      cancel_remote_backup: cancelledLater,
    });

    await byId("backup-remote-notice").waitForDisplayed({ timeout: 20_000 });
    expect(await textOf(byId("backup-remote-notice"))).toBe(BACKUP_CANCELLED_TEXT);
    const calls = await ipcCalls();
    expect(calls.filter((call) => call.command === "cancel_remote_backup")[0].body).toEqual({ id: 7 });
  });

  it("remoto: cancelar uma operação que termina em erro mostra o erro, não o texto de cancelado", async () => {
    await openRemoteBackup({
      ...readyStubs,
      remote_backup_progress: running("backup", 5),
      cancel_remote_backup: {
        value: { outcome: "failed", error: { code: "BACKUP_STORE", message: "x" } },
        gate: false,
        delayMs: 0,
      },
    });
    await byId("backup-remote-cancel").waitForDisplayed({ timeout: 20_000 });
    await clickCentered(byId("backup-remote-cancel"));

    await byId("backup-key-error").waitForDisplayed({ timeout: 20_000 });
    expect(await byId("backup-remote-notice").isExisting()).toBe(false);
  });

  it("remoto: uma restauração que termina fora da tela mostra o pedido de reinício", async () => {
    await openRemoteBackup({ ...readyStubs, remote_backup_progress: running("restore", 2) });
    await byId("backup-remote-progress").waitForDisplayed({ timeout: 20_000 });
    expect(await byId("backup-restart-prompt").isExisting()).toBe(false);

    writePendingRestoreMarker();
    await stubIpc({ ...readyStubs, remote_backup_progress: idle }, true);

    await byId("backup-restart-prompt").waitForDisplayed({ timeout: 20_000 });
    await waitForGone("backup-remote-progress");
  });

  // P44 (progresso/Cancelar da conferência da frase remota): mesmo bloco do bu3, com
  // `kind: "phrase_check"` e o contador de backups verificados.
  it("remoto: a conferência da frase mostra o contador pela consulta periódica e Cancel check", async () => {
    await openRemoteBackup({
      backup_key_status_remote: { value: "must_type_phrase" },
      restore_backup_key_remote: { pending: true },
      remote_backup_progress: { sequence: [{ value: null }, phraseProgress(2)] },
      cancel_remote_backup: cancelledLater,
    });
    await byId("backup-key-restore-phrase").waitForDisplayed({ timeout: 20_000 });
    await browser.waitUntil(async () => (await countCalls("remote_backup_progress")) >= 1, {
      timeout: 10_000,
      timeoutMsg: "a 1ª leitura do progresso deveria ter rodado",
    });
    await byId("backup-key-restore-phrase").setValue("abandon");
    await clickCentered(byId("backup-key-restore-submit"));

    // a 1ª leitura foi `null` (antes de a operação existir); a contagem aparece pela consulta
    // periódica enquanto a mutação está em voo (a mutação fica pendente de propósito).
    await byId("backup-remote-progress").waitForDisplayed({ timeout: 20_000 });
    expect(await textOf(byId("backup-remote-progress"))).toBe("2 backups checked so far.");
    expect(await textOf(byId("backup-remote-cancel"))).toBe("Cancel check");
    await cancelAndExpectNotice(PHRASE_CHECK_CANCELLED_TEXT);
    expect(await byId("backup-key-error").isExisting()).toBe(false);
  });

  it("remoto: cancelar a conferência da frase mantém a frase e mostra o aviso sem erro", async () => {
    await openRemoteBackup({
      backup_key_status_remote: { value: "must_type_phrase" },
      restore_backup_key_remote: { error: { code: "BACKUP_CANCELLED", message: "x" }, delayMs: 500 },
      remote_backup_progress: { value: null, gate: false, delayMs: 0 },
    });
    await byId("backup-key-restore-phrase").waitForDisplayed({ timeout: 20_000 });
    await byId("backup-key-restore-phrase").setValue("abandon");
    await clickCentered(byId("backup-key-restore-submit"));
    await byId("backup-remote-notice").waitForDisplayed({ timeout: 20_000 });
    expect(await textOf(byId("backup-remote-notice"))).toBe(PHRASE_CHECK_CANCELLED_TEXT);
    expect(await byId("backup-key-error").isExisting()).toBe(false);
    expect(await byId("backup-key-restore-phrase").getValue()).toBe("abandon");
    await waitForText(
      byId("backup-key-restore-submit"),
      (got) => got === "Use recovery phrase",
      "a conferência deveria ter respondido",
    );
  });

  it("remoto: quem pediu para cancelar a conferência da frase e voltou à tela ainda recebe o texto", async () => {
    await openRemoteBackup({
      backup_key_status_remote: { error: { code: "BACKUP_ACCOUNT_BUSY", message: "busy" } },
      remote_backup_progress: phraseProgress(1, true),
      cancel_remote_backup: cancelledLater,
    });
    await byId("backup-remote-notice").waitForDisplayed({ timeout: 20_000 });
    expect(await textOf(byId("backup-remote-notice"))).toBe(PHRASE_CHECK_CANCELLED_TEXT);
    expect(await textOf(byId("backup-remote-progress"))).toBe("1 backup checked so far.");
    expect(await byId("backup-key-error").isExisting()).toBe(false);
    const calls = await ipcCalls();
    expect(calls.filter((call) => call.command === "cancel_remote_backup")[0].body).toEqual({ id: 7 });
  });

  it("remoto: cancelar uma conferência da frase que termina em erro mostra o erro, não o texto de cancelado", async () => {
    await openRemoteBackup({
      backup_key_status_remote: { value: "must_type_phrase" },
      remote_backup_progress: phraseProgress(3),
      cancel_remote_backup: {
        value: { outcome: "failed", error: { code: "BACKUP_KEY_ALREADY_CONFIGURED", message: "x" } },
        gate: false,
        delayMs: 0,
      },
    });
    await byId("backup-remote-cancel").waitForDisplayed({ timeout: 20_000 });
    await clickCentered(byId("backup-remote-cancel"));
    await byId("backup-key-error").waitForDisplayed({ timeout: 20_000 });
    expect(await textOf(byId("backup-key-error"))).toBe(
      "This computer already has a backup key, so the phrase was not needed.",
    );
    expect(await byId("backup-remote-notice").isExisting()).toBe(false);
  });

  it("remoto: sair e voltar no meio da conferência da frase mostra o progresso e cancelar mostra o texto", async () => {
    await openRemoteBackup({
      backup_key_status_remote: { error: { code: "BACKUP_ACCOUNT_BUSY", message: "busy" } },
      remote_backup_progress: phraseProgress(4),
      cancel_remote_backup: cancelledLater,
    });
    await byId("backup-remote-progress").waitForDisplayed({ timeout: 20_000 });
    expect(await textOf(byId("backup-remote-progress"))).toBe("4 backups checked so far.");
    expect(await textOf(byId("backup-remote-cancel"))).toBe("Cancel check");
    await remountBackupSection();
    await byId("backup-remote-progress").waitForDisplayed({ timeout: 20_000 });
    expect(await textOf(byId("backup-remote-progress"))).toBe("4 backups checked so far.");
    expect(await textOf(byId("backup-remote-cancel"))).toBe("Cancel check");
    expect(await byId("backup-key-error").isExisting()).toBe(false);
    await cancelAndExpectNotice(PHRASE_CHECK_CANCELLED_TEXT);
    // Depois do cancelamento, a releitura traz a área da frase de volta sem erro.
    await stubIpc(
      {
        backup_key_status_remote: { value: "must_type_phrase" },
        remote_backup_progress: { value: null, gate: false, delayMs: 0 },
      },
      true,
    );
    await waitForGone("backup-remote-progress");
    await byId("backup-key-restore-phrase").waitForDisplayed({ timeout: 20_000 });
    expect(await byId("backup-key-error").isExisting()).toBe(false);
  });

  it("remoto: nova tentativa de conferência limpa o aviso de cancelado", async () => {
    await openRemoteBackup({
      backup_key_status_remote: { value: "must_type_phrase" },
      remote_backup_progress: phraseProgress(1, true),
      cancel_remote_backup: cancelledLater,
    });
    await byId("backup-key-restore-phrase").waitForDisplayed({ timeout: 20_000 });
    await byId("backup-remote-notice").waitForDisplayed({ timeout: 20_000 });
    expect(await textOf(byId("backup-remote-notice"))).toBe(PHRASE_CHECK_CANCELLED_TEXT);

    await stubIpc(
      {
        backup_key_status_remote: { value: "must_type_phrase" },
        remote_backup_progress: { value: null, gate: false, delayMs: 0 },
        restore_backup_key_remote: { value: null, delayMs: 1500 },
      },
      true,
    );
    await waitForGone("backup-remote-progress");
    await byId("backup-key-restore-phrase").setValue("abandon");
    await byId("backup-key-restore-submit").waitForEnabled({ timeout: 10_000 });
    await clickCentered(byId("backup-key-restore-submit"));
    await waitForGone("backup-remote-notice");
    expect(await byId("backup-key-error").isExisting()).toBe(false);
    await waitForText(
      byId("backup-key-restore-submit"),
      (got) => got === "Use recovery phrase",
      "a nova tentativa deveria ter terminado",
    );
    expect(await byId("backup-key-restore-phrase").getValue()).toBe("");
  });

  it("remoto: com a conferência em curso, os controles da conta e o envio da frase ficam desabilitados", async () => {
    await openRemoteBackup({
      backup_key_status_remote: { value: "must_type_phrase" },
      remote_backup_progress: phraseProgress(2),
      cancel_remote_backup: cancelledLater,
    });
    await byId("backup-remote-progress").waitForDisplayed({ timeout: 20_000 });
    await byId("backup-key-restore-phrase").waitForDisplayed({ timeout: 20_000 });
    await byId("backup-key-restore-phrase").setValue("abandon");
    expect(await byId("backup-key-restore-submit").isEnabled()).toBe(false);
    expect(await byId("backup-remote-disconnect").isEnabled()).toBe(false);
    expect(await byId("backup-destination-remote").isEnabled()).toBe(false);
  });

  // P44 (progresso/Cancelar na sonda de status/begin/confirm): `kind: "service_check"`.
  it("remoto: a sonda de status mostra o progresso e Cancel check, e cancelar não refaz a sonda", async () => {
    await openRemoteBackup({
      backup_key_status_remote: { error: { code: "BACKUP_CANCELLED", message: "x" }, delayMs: 5000 },
      remote_backup_progress: serviceCheckProgress(),
      cancel_remote_backup: cancelledQuickly,
    });
    await seeProgress("Checking the Anchor backup service...", "Cancel check");
    await cancelAndExpectNotice(SERVICE_CHECK_CANCELLED_TEXT);
    expect(await byId("backup-key-error").isExisting()).toBe(false);

    // A sonda terminou cancelada: o progresso some, o aviso fica e nada relê o status sozinho.
    await stubIpc(
      {
        backup_key_status_remote: { value: "must_type_phrase" },
        remote_backup_progress: idle,
      },
      true,
    );
    await waitForGone("backup-remote-progress");
    await browser.waitUntil(async () => (await countCalls("backup_key_status_remote")) === 1, {
      timeout: 5_000,
      timeoutMsg: "a sonda cancelada não deveria disparar outra leitura do status",
    });
    expect(await textOf(byId("backup-remote-notice"))).toBe(SERVICE_CHECK_CANCELLED_TEXT);
    expect(await byId("backup-key-error").isExisting()).toBe(false);
    await byId("backup-key-refresh").waitForEnabled({ timeout: 20_000 });
    expect(await textOf(byId("backup-key-refresh"))).toBe("Check service again");

    await clickCentered(byId("backup-key-refresh"));
    await byId("backup-key-restore-phrase").waitForDisplayed({ timeout: 20_000 });
    expect(await byId("backup-remote-notice").isExisting()).toBe(false);
    expect(await byId("backup-key-error").isExisting()).toBe(false);
    expect(await countCalls("backup_key_status_remote")).toBe(2);
  });

  it("remoto: a sonda do begin mostra o progresso e cancelar mantém Create backup key sem erro", async () => {
    await openRemoteBackup({
      backup_key_status_remote: { value: "may_generate" },
      remote_backup_progress: idle,
    });
    await byId("backup-key-create").waitForDisplayed({ timeout: 20_000 });
    await stubIpc(
      {
        backup_key_status_remote: { value: "may_generate" },
        remote_backup_progress: serviceCheckProgress(),
        begin_backup_key_remote: { error: { code: "BACKUP_CANCELLED", message: "x" }, delayMs: 5000 },
        cancel_remote_backup: cancelledQuickly,
      },
      true,
    );
    await clickCentered(byId("backup-key-create"));
    await seeProgress("Checking the Anchor backup service...", "Cancel check");
    await cancelAndExpectNotice(SERVICE_CHECK_CANCELLED_TEXT);
    expect(await byId("backup-key-error").isExisting()).toBe(false);
    await stubIpc(
      {
        backup_key_status_remote: { value: "may_generate" },
        remote_backup_progress: idle,
      },
      true,
    );
    await waitForGone("backup-remote-progress");
    await waitForText(byId("backup-key-create"), (got) => got === "Create backup key", "o botão deveria voltar");
    expect(await byId("backup-key-create").isEnabled()).toBe(true);
    expect(await byId("backup-key-phrase-step").isExisting()).toBe(false);
    expect(await textOf(byId("backup-remote-notice"))).toBe(SERVICE_CHECK_CANCELLED_TEXT);
    expect(await byId("backup-key-error").isExisting()).toBe(false);

    const phrase = Array.from({ length: 24 }, (_, index) => `word${index + 1}`).join(" ");
    await stubIpc(
      {
        backup_key_status_remote: { value: "may_generate" },
        list_encrypted_backups_remote: { value: { versions: [], unreadable: 0 } },
        remote_backup_progress: idle,
        begin_backup_key_remote: { value: { phrase, positions: [1, 2, 3] } },
      },
      true,
    );
    await clickCentered(byId("backup-key-create"));
    await byId("backup-key-phrase").waitForDisplayed({ timeout: 20_000 });
    expect(await byId("backup-remote-notice").isExisting()).toBe(false);
    expect(await byId("backup-key-error").isExisting()).toBe(false);
  });

  it("remoto: a sonda do confirm mostra o progresso e cancelar mantém a etapa e as palavras", async () => {
    const phrase = Array.from({ length: 24 }, (_, index) => `word${index + 1}`).join(" ");
    await openRemoteBackup({
      backup_key_status_remote: { value: "may_generate" },
      list_encrypted_backups_remote: { value: { versions: [], unreadable: 0 } },
      remote_backup_progress: idle,
      begin_backup_key_remote: { value: { phrase, positions: [1, 2, 3] } },
    });
    await byId("backup-key-create").waitForDisplayed({ timeout: 20_000 });
    await clickCentered(byId("backup-key-create"));
    await byId("backup-key-wrote-phrase").waitForDisplayed({ timeout: 20_000 });
    await clickCentered(byId("backup-key-wrote-phrase"));
    await byId("backup-key-answer-1").waitForDisplayed({ timeout: 15_000 });
    await byId("backup-key-answer-1").setValue("word1");
    await byId("backup-key-answer-2").setValue("word2");
    await byId("backup-key-answer-3").setValue("word3");
    const statusCalls = await countCalls("backup_key_status_remote");
    await stubIpc(
      {
        backup_key_status_remote: { value: "may_generate" },
        remote_backup_progress: serviceCheckProgress(),
        confirm_backup_key_remote: { error: { code: "BACKUP_CANCELLED", message: "x" }, delayMs: 5000 },
        cancel_remote_backup: cancelledQuickly,
      },
      true,
    );
    await clickCentered(byId("backup-key-confirm-submit"));
    await seeProgress("Checking the Anchor backup service...", "Cancel check");
    await cancelAndExpectNotice(SERVICE_CHECK_CANCELLED_TEXT);
    expect(await byId("backup-key-error").isExisting()).toBe(false);
    await stubIpc(
      {
        backup_key_status_remote: { value: "may_generate" },
        remote_backup_progress: idle,
      },
      true,
    );
    await waitForGone("backup-remote-progress");
    await waitForText(byId("backup-key-confirm-submit"), (got) => got === "Confirm", "o botão deveria voltar");
    // O cancelamento da sonda do confirm não invalida nem relê o status sozinho.
    expect(await countCalls("backup_key_status_remote")).toBe(statusCalls);
    expect(await byId("backup-key-answer-1").getValue()).toBe("word1");
    expect(await byId("backup-key-answer-2").getValue()).toBe("word2");
    expect(await byId("backup-key-answer-3").getValue()).toBe("word3");
    expect(await textOf(byId("backup-remote-notice"))).toBe(SERVICE_CHECK_CANCELLED_TEXT);

    await stubIpc(
      {
        backup_key_status_remote: { value: "ready" },
        list_encrypted_backups_remote: { value: { versions: [], unreadable: 0 } },
        remote_backup_progress: idle,
        confirm_backup_key_remote: { value: null },
      },
      true,
    );
    await clickCentered(byId("backup-key-confirm-submit"));
    await byId("backup-key-ready").waitForDisplayed({ timeout: 20_000 });
    expect(await byId("backup-remote-notice").isExisting()).toBe(false);
    expect(await byId("backup-key-error").isExisting()).toBe(false);
  });

  it("remoto: quem volta no meio da sonda vê o progresso e cancelar sem reler o status", async () => {
    await openRemoteBackup({
      backup_key_status_remote: { value: "may_generate" },
      remote_backup_progress: idle,
    });
    await byId("backup-key-create").waitForDisplayed({ timeout: 20_000 });
    await stubIpc(
      {
        backup_key_status_remote: { error: { code: "BACKUP_ACCOUNT_BUSY", message: "busy" } },
        remote_backup_progress: serviceCheckProgress(),
        cancel_remote_backup: { value: { outcome: "cancelled" }, gate: false, delayMs: 3000 },
      },
      true,
    );
    await remountBackupSection();
    await byId("backup-remote-progress").waitForDisplayed({ timeout: 20_000 });
    await waitForText(
      byId("backup-remote-progress"),
      (got) => got === "Checking the Anchor backup service...",
      "o progresso da sonda deveria aparecer",
    );
    expect(await byId("backup-key-error").isExisting()).toBe(false);
    const statusCalls = await countCalls("backup_key_status_remote");
    await clickCentered(byId("backup-remote-cancel"));
    await waitForText(byId("backup-remote-cancel"), (got) => got === "Cancelling...", "o botão deveria mudar");
    // O progresso vira idle antes de o cancelamento responder (o guard não pode reler o status).
    await stubIpc(
      {
        backup_key_status_remote: { value: "must_type_phrase" },
        remote_backup_progress: idle,
        cancel_remote_backup: { value: { outcome: "cancelled" }, gate: false, delayMs: 3000 },
      },
      true,
    );
    await waitForGone("backup-remote-progress");
    await byId("backup-remote-notice").waitForDisplayed({ timeout: 20_000 });
    expect(await textOf(byId("backup-remote-notice"))).toBe(SERVICE_CHECK_CANCELLED_TEXT);
    expect(await countCalls("backup_key_status_remote")).toBe(statusCalls);
    expect(await byId("backup-key-restore-phrase").isExisting()).toBe(false);
    expect(await byId("backup-key-error").isExisting()).toBe(false);
    await byId("backup-key-refresh").waitForEnabled({ timeout: 20_000 });
    await clickCentered(byId("backup-key-refresh"));
    await byId("backup-key-restore-phrase").waitForDisplayed({ timeout: 20_000 });
    expect(await byId("backup-remote-notice").isExisting()).toBe(false);
    expect(await byId("backup-key-error").isExisting()).toBe(false);
    expect(await countCalls("backup_key_status_remote")).toBe(statusCalls + 1);
  });

  it("remoto: sonda de status cancelada não relê ao voltar o foco nem ao remontar", async () => {
    await openRemoteBackup({
      backup_key_status_remote: { error: { code: "BACKUP_CANCELLED", message: "x" }, delayMs: 5000 },
      remote_backup_progress: serviceCheckProgress(),
      cancel_remote_backup: cancelledQuickly,
    });
    await seeProgress("Checking the Anchor backup service...", "Cancel check");
    await cancelAndExpectNotice(SERVICE_CHECK_CANCELLED_TEXT);
    const statusCalls = await countCalls("backup_key_status_remote");
    await stubIpc(
      {
        backup_key_status_remote: { value: "must_type_phrase" },
        remote_backup_progress: idle,
      },
      true,
    );
    await waitForGone("backup-remote-progress");
    await byId("backup-key-refresh").waitForEnabled({ timeout: 20_000 });

    await browser.execute(() => window.dispatchEvent(new Event("visibilitychange")));
    await browser.pause(1000);
    expect(await countCalls("backup_key_status_remote")).toBe(statusCalls);
    expect(await byId("backup-key-restore-phrase").isExisting()).toBe(false);
    expect(await textOf(byId("backup-remote-notice"))).toBe(SERVICE_CHECK_CANCELLED_TEXT);

    await remountBackupSection();
    await byId("backup-remote-notice").waitForDisplayed({ timeout: 20_000 });
    expect(await textOf(byId("backup-remote-notice"))).toBe(SERVICE_CHECK_CANCELLED_TEXT);
    expect(await countCalls("backup_key_status_remote")).toBe(statusCalls);
    expect(await byId("backup-key-restore-phrase").isExisting()).toBe(false);
    expect(await byId("backup-key-error").isExisting()).toBe(false);

    await byId("backup-key-refresh").waitForEnabled({ timeout: 20_000 });
    await clickCentered(byId("backup-key-refresh"));
    await byId("backup-key-restore-phrase").waitForDisplayed({ timeout: 20_000 });
    expect(await byId("backup-remote-notice").isExisting()).toBe(false);
    expect(await countCalls("backup_key_status_remote")).toBe(statusCalls + 1);
  });

  it("remoto: cancelar uma sonda cujo cancelamento falha mostra o erro real, não o aviso de cancelado", async () => {
    await openRemoteBackup({
      backup_key_status_remote: { value: "may_generate" },
      remote_backup_progress: idle,
    });
    await byId("backup-key-create").waitForDisplayed({ timeout: 20_000 });
    await stubIpc(
      {
        backup_key_status_remote: { value: "may_generate" },
        remote_backup_progress: serviceCheckProgress(),
        cancel_remote_backup: {
          value: {
            outcome: "failed",
            error: { code: "BACKUP_STORE_SERVICE_UNAVAILABLE", message: "x" },
          },
          gate: false,
          delayMs: 0,
        },
      },
      true,
    );
    await remountBackupSection();
    await byId("backup-remote-progress").waitForDisplayed({ timeout: 20_000 });
    await clickCentered(byId("backup-remote-cancel"));
    await byId("backup-key-error").waitForDisplayed({ timeout: 20_000 });
    expect(await textOf(byId("backup-key-error"))).toBe(
      "The Anchor backup service is not available right now. Try again later.",
    );
    expect(await byId("backup-remote-notice").isExisting()).toBe(false);
  });

  it("remoto: cancelar uma sonda que já terminou mostra o resultado dela sem aviso de cancelado", async () => {
    await openRemoteBackup({
      backup_key_status_remote: { value: "must_type_phrase", delayMs: 3000 },
      remote_backup_progress: serviceCheckProgress(),
      cancel_remote_backup: { value: { outcome: "completed" }, gate: false, delayMs: 0 },
    });
    await byId("backup-remote-progress").waitForDisplayed({ timeout: 20_000 });
    await clickCentered(byId("backup-remote-cancel"));
    await stubIpc(
      {
        backup_key_status_remote: { value: "must_type_phrase" },
        remote_backup_progress: idle,
      },
      true,
    );
    await waitForGone("backup-remote-progress");
    await byId("backup-key-restore-phrase").waitForDisplayed({ timeout: 20_000 });
    expect(await byId("backup-remote-notice").isExisting()).toBe(false);
    expect(await byId("backup-key-error").isExisting()).toBe(false);
  });

  it("remoto: a sonda de status aparece no progresso quando a primeira leitura do progresso veio vazia", async () => {
    await openRemoteBackup({
      backup_key_status_remote: { value: "must_type_phrase", delayMs: 5000 },
      remote_backup_progress: { sequence: [{ value: null, gate: false, delayMs: 0 }, serviceCheckProgress()] },
    });
    await byId("backup-remote-progress").waitForDisplayed({ timeout: 20_000 });
    await waitForText(
      byId("backup-remote-progress"),
      (got) => got === "Checking the Anchor backup service...",
      "o progresso da sonda deveria aparecer",
    );
    expect(await textOf(byId("backup-remote-cancel"))).toBe("Cancel check");
    const matches = await browser.execute(() => {
      const texts = Array.from(document.querySelectorAll("p"))
        .map((el) => (el.textContent ?? "").trim())
        .filter((text) => text === "Checking the Anchor backup service...");
      return texts.length;
    });
    expect(matches).toBe(1);
  });

  it("local: trocar de pasta tira o aviso da pasta anterior", async () => {
    cleanBackupFixtureForRemote();
    writeLocalBackupConfig(tempFolder());
    await reloadWithStubs({
      backup_key_status: { value: "ready" },
      list_encrypted_backups: { sequence: [{ error: FOREIGN_LIST_FAILURE }, { pending: true }] },
      list_foreign_encrypted_backups: { value: FOREIGN_FILES },
      ignore_foreign_encrypted_backups: { value: { ignored: 2, blocking: 0 } },
    });
    await byId("backup-foreign-warning").waitForDisplayed({ timeout: 20_000 });
    await openIgnoreConfirmation();
    await clickCentered(byId("backup-foreign-confirm-submit"));
    await waitForText(
      byId("backup-foreign-notice"),
      (text) => text === "Ignored 2 file(s).",
      "o aviso de ignorados deveria aparecer na pasta",
    );
    await useFolder(tempFolder());
    await waitForGone("backup-foreign-warning");
    await waitForGone("backup-foreign-notice");
    await byId("backup-now").waitForEnabled({ timeout: 10_000 });
  });

  it("local: listar e ignorar chegam aos comandos reais do Rust", async () => {
    cleanBackupFixtureForRemote();
    const folder = tempFolder();
    writeLocalBackupConfig(folder);
    const local = (extra = {}) => ({
      backup_key_status: { value: "ready" },
      list_encrypted_backups: { error: FOREIGN_LIST_FAILURE },
      list_foreign_encrypted_backups: { passthrough: true },
      ignore_foreign_encrypted_backups: { passthrough: true },
      ...extra,
    });
    await reloadWithStubs(local());
    await browser.waitUntil(
      async () =>
        (await byId("backup-foreign").isExisting()) &&
        (await byId("backup-foreign").getAttribute("data-files")) === "0",
      { timeout: 20_000, timeoutMsg: "o comando real deveria responder lista vazia numa pasta nova" },
    );
    expect(await byId("backup-foreign-error").isExisting()).toBe(false);

    await stubIpc(local({ list_foreign_encrypted_backups: { value: [FOREIGN_FILES[0]] } }), true);
    await clickCentered(byId("backup-key-refresh"));
    await openIgnoreConfirmation();
    await clickCentered(byId("backup-foreign-confirm-submit"));
    await byId("backup-foreign-ignore").waitForDisplayed({ timeout: 20_000 });
    await waitForText(
      byId("backup-foreign-notice"),
      (text) => text === "Ignored 0 file(s). 1 file(s) still block backup and restore.",
      "o retorno real do comando deveria chegar à tela com os nomes dos campos",
    );
    const ignored = (await ipcCalls()).filter((call) => call.command === "ignore_foreign_encrypted_backups");
    expect(ignored).toHaveLength(1);
    expect(ignored[0].body).toEqual({ storeDir: folder, files: [FOREIGN_FILES[0]] });
    // sem erro do comando real, o que sobra na tela é o erro (simulado) da lista
    await waitForText(
      byId("backup-key-error"),
      (text) => text === "This folder has backups from a different key or a newer version of Anchor.",
      "o ignorar real não deveria deixar erro na tela",
    );
    expect(await textOf(byId("backup-foreign-warning"))).toContain("Anchor found 1 file(s) in this folder");
  });

  it("remoto: listar e ignorar chegam aos comandos reais do Rust", async () => {
    const real = (extra = {}) =>
      blockedRemote({
        list_foreign_encrypted_backups_remote: { passthrough: true },
        ignore_foreign_encrypted_backups_remote: { passthrough: true },
        ...extra,
      });
    // Sem conta no keyring o comando real recusa: o texto é o do erro dele, não o genérico (que é o
    // que um comando inexistente daria).
    await openRemoteBackup(real());
    await byId("backup-foreign-error").waitForDisplayed({ timeout: 30_000 });
    expect(await textOf(byId("backup-foreign-error"))).toBe(REAL_NO_ACCOUNT_ERROR);

    await stubIpc(real({ list_foreign_encrypted_backups_remote: { value: [FOREIGN_FILES[0]] } }), true);
    await clickCentered(byId("backup-key-refresh"));
    await openIgnoreConfirmation();
    await clickCentered(byId("backup-foreign-confirm-submit"));
    await waitForText(
      byId("backup-key-error"),
      (text) => text === REAL_NO_ACCOUNT_ERROR,
      "o ignorar real sem conta deveria mostrar o erro próprio dele",
      30_000,
    );
  });
});

// O id como o comando real o devolve (`ObjectId` do arca: `manifest/<64 hex>`).
const FOREIGN_FILES = [
  { epoch: 1, id: `manifest/${"11".repeat(32)}` },
  { epoch: 2, id: `manifest/${"22".repeat(32)}` },
];
const FOREIGN_LATE_FILE = { epoch: 3, id: `manifest/${"33".repeat(32)}` };
const ONE_VERSION = {
  versions: [
    { id: REMOTE_VERSION_ID, created_at: 1766000000000, counter: 1, has_database: true, is_tip: true },
  ],
  unreadable: 0,
};
const FOREIGN_LIST_FAILURE = { code: "BACKUP_STORE_FROM_OTHER_KEY_OR_VERSION", message: "newer" };
const FOREIGN_LIST_ERROR_REMOTE =
  "The Anchor backup service has backups from a different key or a newer version of Anchor.";
const FOREIGN_WARNING_REMOTE =
  "Anchor found 2 file(s) on the Anchor backup service marked as made with a newer backup key than this computer has. A newer version of Anchor or someone else writing there could cause this. Backup and restore are blocked while they are there. If you use a newer Anchor on another computer, update this one instead of ignoring them.";
// O que os comandos remotos reais respondem sem credencial no keyring (medido no CI).
const REAL_NO_ACCOUNT_ERROR =
  "The Anchor backup service refused access for this account. The account may not be able to save backups, or the connection may need attention.";

// Os comandos remotos simulados dividem o portão da conta, como os reais.
function blockedRemote(extra = {}) {
  const table = {
    backup_key_status_remote: { value: "ready" },
    list_encrypted_backups_remote: { error: FOREIGN_LIST_FAILURE },
    list_foreign_encrypted_backups_remote: { value: FOREIGN_FILES },
    ...extra,
  };
  return Object.fromEntries(
    Object.entries(table).map(([command, stub]) => [
      command,
      stub.passthrough || stub.pending ? stub : { gate: true, delayMs: 150, ...stub },
    ]),
  );
}

// Espera pelo DOM, sem referência ao elemento: o `waitForExist` reverso já respondeu "stale element"
// quando o nó saiu no meio da consulta.
async function waitForGone(testid) {
  await browser.waitUntil(
    () => browser.execute((id) => document.querySelector(`[data-testid="${id}"]`) === null, testid),
    { timeout: 20_000, timeoutMsg: `${testid} deveria sair da tela` },
  );
}

async function countCalls(name) {
  return (await ipcCalls()).filter((call) => call.command === name).length;
}

// Recarrega a janela (o cache das queries não passa de um caso ao outro), instala os stubs e abre
// Settings → Backup.
async function reloadWithStubs(stubs) {
  await browser.refresh();
  const workspace = await $(`//button[normalize-space(.)="${WORKSPACE}"]`);
  await workspace.waitForDisplayed({ timeout: 60_000 });
  await workspace.click();
  await byId("nav-home").waitForDisplayed({ timeout: 30_000 });
  await stubIpc(stubs);
  await openSettingsSection("Backup");
  await byId("backup-key-section").waitForDisplayed({ timeout: 20_000 });
}

async function openRemoteBackup(stubs) {
  cleanBackupFixtureForRemote();
  writeRemoteBackupConfig();
  await reloadWithStubs(stubs);
}

async function openIgnoreConfirmation() {
  await byId("backup-foreign-ignore").waitForDisplayed({ timeout: 20_000 });
  await clickCentered(byId("backup-foreign-ignore"));
  await byId("backup-foreign-confirm").waitForDisplayed({ timeout: 10_000 });
}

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
