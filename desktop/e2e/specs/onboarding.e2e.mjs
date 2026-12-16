import { $, browser, expect } from "@wdio/globals";
import { byId, createWorkspace, sql, storedModules, textOf, waitForStart } from "./helpers.mjs";

// P38, etapa 4 (ADR 0009) — onboarding dos módulos: num banco novo (`app_modules` vazia) o app pergunta o
// que usar antes da escolha de Workspace, grava a escolha inteira e não pergunta de novo.
// Cada spec abre app e banco novos (`wdio.conf.mjs`); a escolha só se faz uma vez por banco, então cada caso
// depois do primeiro esvazia `app_modules` e recarrega a janela para ver a tela outra vez.

const WORKSPACE = "E2E Onboarding";
const DEFAULTS = "alertas=1,backup=0,financas=1,importacao=1,wallet_viewer=0";
const box = (id) => byId(`onboarding-module-${id}`);
// Os casos depois do 1º não dependem do Workspace que ele cria: a migration já deixa um ("Meu Workspace") em todo banco.
const workspaceButton = () => {
  const name = sql("SELECT name FROM workspace ORDER BY id LIMIT 1");
  expect(name).not.toBe("");
  return $(`//button[normalize-space(.)="${name}"]`);
};

// Tela do onboarding pronta: o botão só habilita depois de `get_modules` voltar, e as caixas vêm da mesma leitura.
async function onboardingReady() {
  await byId("onboarding-continue").waitForEnabled({ timeout: 60_000 });
  await box("financas").waitForDisplayed({ timeout: 10_000 });
}

async function resetOnboarding() {
  sql("DELETE FROM app_modules");
  await browser.refresh();
  await onboardingReady();
}

async function openWorkspace() {
  await workspaceButton().waitForDisplayed({ timeout: 60_000 });
  await workspaceButton().click();
  await byId("nav-home").waitForDisplayed({ timeout: 30_000 });
}

describe("Anchor — onboarding dos módulos na primeira abertura", () => {
  it("com banco novo abre no onboarding e, continuando com o padrão, grava o padrão e leva ao Workspace", async () => {
    await waitForStart();
    expect(await byId("workspace-name").isExisting()).toBe(false);
    expect(storedModules()).toBe("");
    await onboardingReady();
    await byId("onboarding-continue").click();

    await createWorkspace(WORKSPACE);
    await byId("nav-home").waitForDisplayed({ timeout: 30_000 });
    expect(storedModules()).toBe(DEFAULTS);
  });

  it("lista o núcleo fixo, os opcionais no padrão, o wallet viewer desmarcado com o aviso e o Sync indisponível", async () => {
    await resetOnboarding();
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
    const notice = await textOf(byId("onboarding-wallet-notice"));
    expect(notice).toContain("public RPC providers");
    expect(notice).toContain("Esplora");
    expect(await box("backup").isSelected()).toBe(false);
    expect(await box("backup").isEnabled()).toBe(true);
    expect(await box("sync").isSelected()).toBe(false);
    expect(await box("sync").isEnabled()).toBe(false);
  });

  it("desmarcar Finanças desmarca a Importação, e marcar a Importação marca Finanças", async () => {
    await resetOnboarding();
    await box("financas").click();
    expect(await box("financas").isSelected()).toBe(false);
    expect(await box("importacao").isSelected()).toBe(false);

    await box("importacao").click();
    expect(await box("importacao").isSelected()).toBe(true);
    expect(await box("financas").isSelected()).toBe(true);
  });

  it("desmarcar só os Alertas e continuar grava a escolha e esconde a aba Alerts", async () => {
    await resetOnboarding();
    await box("alertas").click();
    expect(await box("alertas").isSelected()).toBe(false);
    await byId("onboarding-continue").click();

    await openWorkspace();
    expect(storedModules()).toBe("alertas=0,backup=0,financas=1,importacao=1,wallet_viewer=0");
    // Premissa: as outras abas já renderizaram; só então a ausência da aba Alerts diz algo.
    await byId("nav-portfolio").waitForDisplayed({ timeout: 10_000 });
    await byId("nav-finances").waitForDisplayed({ timeout: 10_000 });
    await byId("nav-alerts").waitForExist({ reverse: true, timeout: 15_000 });
    // O wallet viewer ficou desmarcado: a aba Wallets não aparece (a presença é o caso do fim).
    await byId("nav-wallets").waitForExist({ reverse: true, timeout: 15_000 });
  });

  it("depois de escolher, recarregar a janela vai direto à escolha de Workspace", async () => {
    await resetOnboarding();
    await byId("onboarding-continue").click();
    await workspaceButton().waitForDisplayed({ timeout: 60_000 });
    expect(storedModules()).toBe(DEFAULTS);

    await browser.refresh();
    await workspaceButton().waitForDisplayed({ timeout: 60_000 });
    expect(await byId("onboarding-continue").isExisting()).toBe(false);
  });

  it("marcar o wallet viewer liga a aba Wallets na mesma sessão", async () => {
    await resetOnboarding();
    await box("wallet_viewer").click();
    expect(await box("wallet_viewer").isSelected()).toBe(true);
    await byId("onboarding-continue").click();

    await openWorkspace();
    expect(storedModules()).toBe("alertas=1,backup=0,financas=1,importacao=1,wallet_viewer=1");
    await byId("nav-wallets").waitForDisplayed({ timeout: 20_000 });
    await byId("nav-alerts").waitForDisplayed({ timeout: 10_000 });
  });
});
