import os from "node:os";
import path from "node:path";
import fs from "node:fs";
import { $, browser, expect } from "@wdio/globals";
import { byId, clickCentered, enterWorkspace, sql, storedModules } from "./helpers.mjs";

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

describe("Anchor — restaurar um backup atualiza a tela (P43, P58)", () => {
  it("depois do restore, volta à escolha de Workspace com o resumo, e os módulos do arquivo valem", async () => {
    await enterWorkspace(WORKSPACE);
    await stubFileDialogs(backupPath);
    await byId("open-settings").click();

    await setModule("backup", true);
    await openSettingsSection("Backup");
    await byId("backup-key-section").waitForDisplayed({ timeout: 20_000 });
    await clickCentered(button("Export backup"));
    await $('//p[starts-with(normalize-space(.), "Done —")]').waitForDisplayed({ timeout: 30_000 });

    await setModule("backup", false);
    await setModule("alertas", false);
    await openSettingsSection("Backup");
    await byId("backup-key-section").waitForExist({ reverse: true, timeout: 20_000 });

    await importBackup();
    await gateTitle().waitForDisplayed({ timeout: 30_000 });
    await restoredText().waitForDisplayed();
    expect(await byId("settings-back").isExisting()).toBe(false);
    // Premissa: o banco restaurado tem os dois módulos ligados.
    expect(sql("SELECT enabled FROM app_modules WHERE module = 'backup'")).toBe("1");
    expect(sql("SELECT enabled FROM app_modules WHERE module = 'alertas'")).toBe("1");

    await clickCentered(button(WORKSPACE));
    // A aba vem da leitura de módulos do App, que não é remontado: só a releitura do restore a traz.
    await byId("nav-alerts").waitForDisplayed({ timeout: 20_000 });
    await byId("open-settings").click();
    await openSettingsSection("Backup");
    await byId("backup-key-section").waitForDisplayed({ timeout: 20_000 });
  });

  it("o resumo do restore não volta na próxima troca de Workspace", async () => {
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

    await importBackup();
    await $('//p[starts-with(normalize-space(.), "JSON error:")]').waitForDisplayed({ timeout: 20_000 });
    expect(await byId("settings-back").isExisting()).toBe(true);
    expect(await gateTitle().isExisting()).toBe(false);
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
    await $('//p[normalize-space(.)="the database was restored, but (e2e)"]').waitForDisplayed();
  });

  it("restore que termina depois de a pessoa sair de Settings também volta à escolha", async () => {
    await goToBackupSettings();
    await stubFileDialogs(backupPath);
    await stubIpc({
      import_workspace_backup: {
        delayMs: 3_000,
        body: {
          table_count: 1,
          row_count: 1,
          attachment_count: 0,
          attachments_skipped: 0,
          attachments_skipped_names: 0,
        },
      },
    });

    await importBackup();
    await byId("settings-back").click();
    await byId("nav-alerts").waitForDisplayed();
    await gateTitle().waitForDisplayed({ timeout: 20_000 });
    await restoredText().waitForDisplayed();
  });
});
