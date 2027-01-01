import os from "node:os";
import path from "node:path";
import fs from "node:fs";
import { $, browser, expect } from "@wdio/globals";
import { byId, clickCentered, enterWorkspace, sql, storedModules } from "./helpers.mjs";

// P43 (11): restaurar um backup troca o banco por baixo da tela, que precisa reler tudo. O que a
// tela de Settings mostra de forma visível é a seção da chave de backup, ligada pelo módulo
// `backup` (`app_modules`, dentro do arquivo restaurado).

const dir = fs.mkdtempSync(path.join(os.tmpdir(), "anchor-e2e-restore-"));
const backupPath = path.join(dir, "backup.json");

// Stub dos diálogos nativos de salvar e abrir na borda do IPC (o diálogo GTK não é dirigido pelo
// WebDriver): os dois devolvem o mesmo caminho, e os comandos de exportar e importar são os reais.
async function stubFileDialogs(chosen) {
  await browser.execute((file) => {
    const originalFetch = window.fetch;
    window.fetch = function (input, init) {
      const url = typeof input === "string" ? input : input?.url ?? "";
      let command = "";
      try {
        command = decodeURIComponent(new URL(url).pathname.replace(/^\//, ""));
      } catch {
        command = "";
      }
      if (command !== "plugin:dialog|save" && command !== "plugin:dialog|open") {
        return originalFetch.call(window, input, init);
      }
      return Promise.resolve({
        headers: {
          get(name) {
            const key = String(name).toLowerCase();
            if (key === "tauri-response") return "ok";
            if (key === "content-type") return "application/json";
            return null;
          },
        },
        json: () => Promise.resolve(file),
      });
    };
  }, chosen);
}

async function openSettingsSection(name) {
  await byId(`settings-section-${name}`).click();
}

const button = (label) => $(`//button[normalize-space(.)="${label}"]`);

async function setBackupModule(enabled) {
  await openSettingsSection("Modules");
  const toggle = byId("module-toggle-backup");
  await toggle.waitForDisplayed({ timeout: 20_000 });
  await clickCentered(toggle);
  await browser.waitUntil(() => storedModules().includes(`backup=${enabled ? 1 : 0}`), {
    timeoutMsg: `o módulo backup não ficou ${enabled ? "ligado" : "desligado"}`,
  });
}

describe("Anchor — restaurar um backup atualiza a tela (P43)", () => {
  it("depois do restore, o módulo que o arquivo traz ligado volta a aparecer sem reabrir o app", async () => {
    await enterWorkspace("Restore E2E");
    await stubFileDialogs(backupPath);
    await byId("open-settings").click();

    await setBackupModule(true);
    await openSettingsSection("Backup");
    await byId("backup-key-section").waitForDisplayed({ timeout: 20_000 });
    await clickCentered(button("Export backup"));
    await $('//p[starts-with(normalize-space(.), "Done —")]').waitForDisplayed({ timeout: 30_000 });

    await setBackupModule(false);
    await openSettingsSection("Backup");
    await byId("backup-key-section").waitForExist({ reverse: true, timeout: 20_000 });

    await clickCentered(button("Import backup"));
    await clickCentered(button("Confirm — overwrite all data?"));
    await $('//p[starts-with(normalize-space(.), "Restored —")]').waitForDisplayed({ timeout: 30_000 });
    // Premissa: o banco restaurado tem o módulo ligado.
    expect(sql("SELECT enabled FROM app_modules WHERE module = 'backup'")).toBe("1");

    await byId("backup-key-section").waitForDisplayed({ timeout: 20_000 });
  });

  // Reler à toa bate na conta do backup remoto, que recusa um comando enquanto outro está em voo.
  it("cancelar o diálogo de importar não relê nada", async () => {
    await setBackupModule(false);
    await openSettingsSection("Backup");
    await byId("backup-key-section").waitForExist({ reverse: true, timeout: 20_000 });
    // Muda o banco por fora: só uma releitura faria a seção reaparecer.
    sql("UPDATE app_modules SET enabled = 1 WHERE module = 'backup'");
    await stubFileDialogs(null);

    await clickCentered(button("Import backup"));
    await clickCentered(button("Confirm — overwrite all data?"));
    await button("Import backup").waitForDisplayed({ timeout: 20_000 });
    await browser.pause(2_000);
    expect(await byId("backup-key-section").isExisting()).toBe(false);
  });
});
