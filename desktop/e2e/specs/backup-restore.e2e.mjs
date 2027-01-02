import os from "node:os";
import path from "node:path";
import fs from "node:fs";
import { $, browser, expect } from "@wdio/globals";
import {
  byId,
  clickCentered,
  enterWorkspace,
  sql,
  storedModules,
  textOf,
  waitForText,
} from "./helpers.mjs";

// P43 (11): restaurar um backup troca o banco por baixo da tela, que precisa reler tudo.
// P58: e o id do Workspace aberto passa a ser o do arquivo, então a tela volta à escolha de Workspace.

const WORKSPACE = "Restore E2E";

const dir = fs.mkdtempSync(path.join(os.tmpdir(), "anchor-e2e-restore-"));
const backupPath = path.join(dir, "backup.json");
const brokenPath = path.join(dir, "broken.json");

// Stub na borda do IPC: `replies` diz, por comando, o que responder no lugar do Rust
// (`{ body, error?, delayMs? }`). Comando que não está na lista segue para o app de verdade. O stub
// mais novo vence; `{}` não muda nada do anterior.
async function stubIpc(replies) {
  await browser.execute((table) => {
    const originalFetch = window.fetch;
    window.fetch = function (input, init) {
      const url = typeof input === "string" ? input : input?.url ?? "";
      let command = "";
      try {
        command = decodeURIComponent(new URL(url).pathname.replace(/^\//, ""));
      } catch {
        command = "";
      }
      if (!Object.prototype.hasOwnProperty.call(table, command)) {
        return originalFetch.call(window, input, init);
      }
      const reply = table[command];
      const response = {
        headers: {
          get(name) {
            const key = String(name).toLowerCase();
            if (key === "tauri-response") return reply.error ? "error" : "ok";
            if (key === "content-type") return "application/json";
            return null;
          },
        },
        json: () => Promise.resolve(reply.body),
      };
      return new Promise((resolve) => setTimeout(() => resolve(response), reply.delayMs ?? 0));
    };
  }, replies);
}

// Os diálogos nativos de salvar e abrir (o diálogo GTK não é dirigido pelo WebDriver): os dois
// devolvem o mesmo caminho, e os comandos de exportar e importar são os reais.
const stubFileDialogs = (chosen) =>
  stubIpc({ "plugin:dialog|save": { body: chosen }, "plugin:dialog|open": { body: chosen } });

async function openSettingsSection(name) {
  await byId(`settings-section-${name}`).click();
}

const button = (label) => $(`//button[normalize-space(.)="${label}"]`);
const gateTitle = () => $('//*[normalize-space(text())="Choose a Workspace"]');
const restoredText = () => $('//p[starts-with(normalize-space(.), "Restored —")]');
const incompleteText = () => $('//p[normalize-space(.)="the database was restored, but (e2e)"]');
// Em Settings a mensagem se repete com o rótulo, para não passar por resposta ao que está na tela.
const lastRestoredText = () => $('//p[starts-with(normalize-space(.), "Last restore: Restored —")]');
const lastIncompleteText = () => $('//p[normalize-space(.)="Last restore: the database was restored, but (e2e)"]');
const anyRestoreMessage = () =>
  $('//p[contains(normalize-space(.), "Restored —") or contains(normalize-space(.), "restored, but (e2e)")]');

// Chega em Settings → Backup de onde quer que o teste anterior tenha parado.
async function goToBackupSettings() {
  if (await gateTitle().isExisting()) await clickCentered(button(WORKSPACE));
  if (!(await byId("settings-back").isExisting())) {
    await byId("open-settings").waitForDisplayed({ timeout: 20_000 });
    await byId("open-settings").click();
  }
  await openSettingsSection("Backup");
  await button("Import backup").waitForDisplayed({ timeout: 20_000 });
}

async function importBackup() {
  await clickCentered(button("Import backup"));
  await clickCentered(button("Confirm — overwrite all data?"));
}

async function setModule(module, enabled) {
  await openSettingsSection("Modules");
  const toggle = byId(`module-toggle-${module}`);
  await toggle.waitForDisplayed({ timeout: 20_000 });
  await clickCentered(toggle);
  await browser.waitUntil(() => storedModules().includes(`${module}=${enabled ? 1 : 0}`), {
    timeoutMsg: `o módulo ${module} não ficou ${enabled ? "ligado" : "desligado"}`,
  });
}

async function setWalletViewer(enabled) {
  await openSettingsSection("Wallet viewer");
  const toggle = byId("wallet-viewer-toggle");
  await toggle.waitForEnabled({ timeout: 20_000 });
  const wanted = enabled ? "On" : "Off";
  if ((await textOf(byId("wallet-viewer-status"))) !== wanted) await clickCentered(toggle);
  await waitForText(byId("wallet-viewer-status"), (text) => text === wanted, `o wallet viewer não ficou ${wanted}`);
}

const selected = (name) => $(`//button[@role="combobox"][contains(normalize-space(.), "${name}")]`);

describe("Anchor — restaurar um backup atualiza a tela (P43, P58)", () => {
  it("depois do restore, volta à escolha de Workspace com o resumo, e os módulos do arquivo valem", async () => {
    await enterWorkspace(WORKSPACE);
    await stubFileDialogs(backupPath);
    await byId("open-settings").click();

    await setModule("backup", true);
    await setWalletViewer(true);
    await openSettingsSection("Backup");
    await byId("backup-key-section").waitForDisplayed({ timeout: 20_000 });
    await clickCentered(button("Export backup"));
    await $('//p[starts-with(normalize-space(.), "Done —")]').waitForDisplayed({ timeout: 30_000 });

    await setModule("backup", false);
    await setWalletViewer(false);
    // Premissa: com o visualizador desligado, a aba não existe.
    await byId("settings-back").click();
    await byId("open-settings").waitForDisplayed();
    expect(await byId("nav-wallets").isExisting()).toBe(false);
    await byId("open-settings").click();
    await openSettingsSection("Backup");
    await byId("backup-key-section").waitForExist({ reverse: true, timeout: 20_000 });

    await importBackup();
    await gateTitle().waitForDisplayed({ timeout: 30_000 });
    await restoredText().waitForDisplayed();
    expect(await byId("settings-back").isExisting()).toBe(false);
    // Premissa: o banco restaurado tem o módulo ligado.
    expect(sql("SELECT enabled FROM app_modules WHERE module = 'backup'")).toBe("1");

    await clickCentered(button(WORKSPACE));
    // Essa leitura só é observada pelo App, que não é remontado: só a releitura do restore traz a aba.
    await byId("nav-wallets").waitForDisplayed({ timeout: 20_000 });
    await byId("open-settings").click();
    await openSettingsSection("Backup");
    await byId("backup-key-section").waitForDisplayed({ timeout: 20_000 });
    // E o resumo se repete ao lado do botão de importar.
    await lastRestoredText().waitForDisplayed();
  });

  it("o resumo do restore não volta à escolha na próxima troca de Workspace", async () => {
    await goToBackupSettings();
    await stubFileDialogs(backupPath);
    await importBackup();
    await gateTitle().waitForDisplayed({ timeout: 30_000 });
    await restoredText().waitForDisplayed();

    await clickCentered(button(WORKSPACE));
    await byId("open-settings").waitForDisplayed({ timeout: 20_000 });
    await button("Switch Workspace").click();
    await gateTitle().waitForDisplayed();
    expect(await restoredText().isExisting()).toBe(false);
  });

  // P59 — o arquivo leva o banco inteiro, e o restore o troca inteiro: a tela não fala em um só Workspace.
  const paragraph = (text) => $(`//p[normalize-space(.)="${text}"]`);

  it("a seção de backup diz que o arquivo leva todos os Workspaces", async () => {
    await goToBackupSettings();
    await paragraph(
      "Save or restore a snapshot of all your Workspaces (data + attachments) as a single file on this computer. This is a manual, on-demand snapshot — different from the continuous multi-device sync feature.",
    ).waitForDisplayed();
  });

  it("o aviso de importar diz que troca todos os Workspaces e remove os que não estão no arquivo", async () => {
    await goToBackupSettings();
    await paragraph(
      "This replaces the data of all your Workspaces with the contents of the backup file. Workspaces that are not in the file are removed. It cannot be undone.",
    ).waitForDisplayed();
  });

  // P60 — só a reação da tela: a contagem é coberta pelos testes do Rust.
  it("o resumo do export diz quantos anexos listados não foram achados", async () => {
    await goToBackupSettings();
    await stubFileDialogs(backupPath);
    await stubIpc({
      export_workspace_backup: {
        body: {
          table_count: 1,
          row_count: 1,
          attachment_count: 0,
          attachments_skipped: 0,
          attachments_skipped_names: 0,
          attachments_missing: 2,
        },
      },
    });

    await button("Export backup").click();
    await paragraph(
      "Done — 1 tables, 1 rows, 0 attachments (2 attachments listed in Anchor were not found on disk and are not in this file).",
    ).waitForDisplayed();
  });

  // Reler à toa bate na conta do backup remoto, que recusa um comando enquanto outro está em voo.
  it("cancelar o diálogo de importar não relê nada e não sai da tela", async () => {
    await goToBackupSettings();
    await setModule("backup", false);
    await openSettingsSection("Backup");
    await byId("backup-key-section").waitForExist({ reverse: true, timeout: 20_000 });
    // Muda o banco por fora: só uma releitura faria a seção reaparecer.
    sql("UPDATE app_modules SET enabled = 1 WHERE module = 'backup'");
    await stubFileDialogs(null);

    await importBackup();
    await button("Import backup").waitForDisplayed({ timeout: 20_000 });
    await browser.pause(2_000);
    expect(await byId("backup-key-section").isExisting()).toBe(false);
    expect(await byId("settings-back").isExisting()).toBe(true);
  });

  it("arquivo recusado antes da troca do banco: o erro fica na tela e o Workspace segue aberto", async () => {
    await goToBackupSettings();
    fs.writeFileSync(brokenPath, "not a backup");
    await stubFileDialogs(brokenPath);
    // Premissa: o resumo do último restore está na tela.
    await lastRestoredText().waitForDisplayed();

    await importBackup();
    await $('//p[starts-with(normalize-space(.), "JSON error:")]').waitForDisplayed({ timeout: 20_000 });
    expect(await byId("settings-back").isExisting()).toBe(true);
    expect(await gateTitle().isExisting()).toBe(false);
    // Arquivo recusado não é um restore: a mensagem do último continua.
    expect(await lastRestoredText().isExisting()).toBe(true);
  });

  // Só a reação da tela: o erro é montado aqui, quem o produz é coberto pelos testes do Rust.
  it("restore incompleto (banco já trocado) também volta à escolha, com a mensagem do erro", async () => {
    await goToBackupSettings();
    await stubFileDialogs(backupPath);
    await stubIpc({
      import_workspace_backup: {
        error: true,
        body: { code: "RESTORE_INCOMPLETE", message: "the database was restored, but (e2e)" },
      },
    });

    await importBackup();
    await gateTitle().waitForDisplayed({ timeout: 20_000 });
    await incompleteText().waitForDisplayed();

    // A mensagem manda restaurar de novo: ela acompanha a pessoa até o botão de importar.
    await goToBackupSettings();
    await lastIncompleteText().waitForDisplayed();
  });

  it("restore que termina depois de a pessoa sair de Settings também volta à escolha", async () => {
    await goToBackupSettings();
    await stubFileDialogs(backupPath);
    await stubIpc({
      import_workspace_backup: {
        delayMs: 8_000,
        body: {
          table_count: 1,
          row_count: 1,
          attachment_count: 0,
          attachments_skipped: 0,
          attachments_skipped_names: 2,
        },
      },
    });

    // Premissa: a mensagem do restore anterior está na tela antes deste começar.
    await lastIncompleteText().waitForDisplayed();

    await importBackup();
    // Enquanto este restore roda, ela some: senão pareceria que ele já terminou.
    await button("Importing...").waitForDisplayed();
    expect(await anyRestoreMessage().isExisting()).toBe(false);
    await byId("settings-back").click();
    await byId("open-settings").waitForDisplayed();
    await gateTitle().waitForDisplayed({ timeout: 30_000 });
    // O aviso de anexos que não entraram vai junto para a escolha.
    await waitForText(restoredText(), (text) => text.includes("2 attachments were not restored"), "sem o aviso");

    // Em Settings fica só a mensagem do restore mais novo.
    await goToBackupSettings();
    await waitForText(lastRestoredText(), (text) => text.includes("2 attachments were not restored"), "sem o aviso");
    expect(await lastIncompleteText().isExisting()).toBe(false);
  });

  it("não sobra na tela o id de carteira do banco antigo", async () => {
    // A recarga limpa os stubs e o cache dos testes anteriores.
    await browser.refresh();
    await byId("workspace-name").waitForDisplayed({ timeout: 60_000 });
    await clickCentered(button(WORKSPACE));
    await byId("open-settings").waitForDisplayed({ timeout: 20_000 });
    const workspace = sql(`SELECT id FROM workspace WHERE name = '${WORKSPACE}'`);
    sql(`DELETE FROM portfolio WHERE workspace_id = ${workspace}`);
    sql(
      `INSERT INTO portfolio (workspace_id, name, created_at) VALUES (${workspace}, 'From backup', '2026-01-01T00:00:00Z')`,
    );
    await goToBackupSettings();
    await stubFileDialogs(backupPath);
    await clickCentered(button("Export backup"));
    await $('//p[starts-with(normalize-space(.), "Done —")]').waitForDisplayed({ timeout: 30_000 });
    // No banco atual a carteira do mesmo Workspace tem outro id.
    sql(`UPDATE portfolio SET id = id + 1000, name = 'Old screen' WHERE workspace_id = ${workspace}`);
    await byId("settings-back").click();
    await byId("nav-portfolio").click();
    await selected("Old screen").waitForDisplayed({ timeout: 20_000 });

    await goToBackupSettings();
    await importBackup();
    await gateTitle().waitForDisplayed({ timeout: 30_000 });
    await clickCentered(button(WORKSPACE));
    await selected("From backup").waitForDisplayed({ timeout: 20_000 });
  });
});
