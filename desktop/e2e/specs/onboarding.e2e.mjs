import { $, browser, expect } from "@wdio/globals";
import { byId, enterWorkspace, sql, textOf } from "./helpers.mjs";

// P38, etapa 4 (ADR 0009) — onboarding dos módulos: num banco novo (`app_modules` vazia) o app pergunta o
// que usar antes da escolha de Workspace, grava a escolha inteira e não pergunta de novo.
// Cada spec abre app e banco novos (`wdio.conf.mjs`); a escolha só se faz uma vez por banco, então os
// casos que precisam da tela outra vez esvaziam `app_modules` e recarregam a janela.

const WORKSPACE = "E2E Onboarding";
const box = (id) => byId(`onboarding-module-${id}`);

async function resetOnboarding() {
  sql("DELETE FROM app_modules");
  await browser.refresh();
  await byId("onboarding-continue").waitForDisplayed({ timeout: 60_000 });
}

const stored = () => sql("SELECT group_concat(module || '=' || enabled, ',') FROM (SELECT * FROM app_modules ORDER BY module)");

describe("Anchor — onboarding dos módulos na primeira abertura", () => {
  it("com banco novo, o app abre no onboarding e não na escolha de Workspace", async () => {
    await byId("onboarding-continue").waitForDisplayed({ timeout: 60_000 });
    expect(await byId("workspace-name").isExisting()).toBe(false);
    expect(sql("SELECT count(*) FROM app_modules")).toBe("0");
  });

  it("lista o núcleo fixo, os opcionais no padrão, o wallet viewer desmarcado com o aviso e o Sync indisponível", async () => {
    for (const id of ["teses", "carteira"]) {
      expect(await box(id).isSelected()).toBe(true);
      expect(await box(id).isEnabled()).toBe(false);
    }
    for (const id of ["financas", "importacao", "alertas"]) {
      expect(await box(id).isSelected()).toBe(true);
      expect(await box(id).isEnabled()).toBe(true);
    }
    expect(await box("wallet_viewer").isSelected()).toBe(false);
    expect(await box("wallet_viewer").isEnabled()).toBe(true);
    expect(await textOf(byId("onboarding-wallet-notice"))).toContain("public RPC providers");
    expect(await box("sync").isSelected()).toBe(false);
    expect(await box("sync").isEnabled()).toBe(false);
  });

  it("desmarcar Finanças desmarca a Importação, e marcar a Importação marca Finanças", async () => {
    await box("financas").click();
    expect(await box("financas").isSelected()).toBe(false);
    expect(await box("importacao").isSelected()).toBe(false);

    await box("importacao").click();
    expect(await box("importacao").isSelected()).toBe(true);
    expect(await box("financas").isSelected()).toBe(true);
  });

  it("desmarcar só os Alertas e continuar grava a escolha e esconde a aba Alerts", async () => {
    await box("alertas").click();
    expect(await box("alertas").isSelected()).toBe(false);
    await byId("onboarding-continue").click();

    await enterWorkspace(WORKSPACE);
    await byId("nav-home").waitForDisplayed({ timeout: 30_000 });
    expect(stored()).toBe("alertas=0,financas=1,importacao=1,wallet_viewer=0");
    await byId("nav-alerts").waitForExist({ reverse: true, timeout: 15_000 });
    await byId("nav-wallets").waitForExist({ reverse: true, timeout: 15_000 });
  });

  it("depois de escolher, recarregar a janela vai direto à escolha de Workspace", async () => {
    await browser.refresh();
    const button = await $(`//button[normalize-space(.)="${WORKSPACE}"]`);
    await button.waitForDisplayed({ timeout: 60_000 });
    expect(await byId("onboarding-continue").isExisting()).toBe(false);
  });

  it("marcar o wallet viewer liga a aba Wallets na mesma sessão", async () => {
    await resetOnboarding();
    await box("wallet_viewer").click();
    expect(await box("wallet_viewer").isSelected()).toBe(true);
    await byId("onboarding-continue").click();

    await $(`//button[normalize-space(.)="${WORKSPACE}"]`).waitForDisplayed({ timeout: 60_000 });
    await $(`//button[normalize-space(.)="${WORKSPACE}"]`).click();
    await byId("nav-home").waitForDisplayed({ timeout: 30_000 });
    expect(stored()).toBe("alertas=1,financas=1,importacao=1,wallet_viewer=1");
    await byId("nav-wallets").waitForDisplayed({ timeout: 20_000 });
    await byId("nav-alerts").waitForDisplayed({ timeout: 10_000 });
  });
});
