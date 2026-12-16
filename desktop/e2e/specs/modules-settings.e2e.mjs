import { $, browser, expect } from "@wdio/globals";
import { byId, clickCentered, enterWorkspace, sql, storedModules, textOf, waitForText } from "./helpers.mjs";

// P38, etapa 5 (ADR 0009) — Settings → Modules: ligar e desligar módulos depois do onboarding. O backend
// recusa o que não pode (núcleo, indisponível, desligar quem outro exige); a tela só some com o que ele recusa.
// Cada spec abre app e banco novos (`wdio.conf.mjs`); o 1º caso passa pelo onboarding, e os outros semeiam
// `app_modules` por SQL e recarregam a janela (que volta à escolha de Workspace).

const WORKSPACE = "E2E Modulos Settings";
const ALL_ON = "alertas=1,backup=0,financas=1,importacao=1,wallet_viewer=0";

function setModules({ alertas, financas, importacao }) {
  sql("DELETE FROM app_modules");
  const row = (module, enabled) =>
    sql(
      "INSERT INTO app_modules (module, enabled, updated_at) " +
        `VALUES ('${module}', ${enabled ? 1 : 0}, '2026-12-12T00:00:00Z')`,
    );
  row("alertas", alertas);
  row("financas", financas);
  row("importacao", importacao);
  row("wallet_viewer", false);
  row("backup", false);
}

// Recarrega a janela com os módulos semeados e entra no 1º Workspace do banco (a migration já deixa um
// em todo banco), sem depender de o caso anterior ter criado o seu.
async function reopen(modules) {
  setModules(modules);
  const name = sql("SELECT name FROM workspace ORDER BY id LIMIT 1");
  expect(name).not.toBe("");
  await browser.refresh();
  const button = await $(`//button[normalize-space(.)="${name}"]`);
  await button.waitForDisplayed({ timeout: 60_000 });
  await button.click();
  await byId("nav-home").waitForDisplayed({ timeout: 30_000 });
}

const status = (id) => byId(`module-status-${id}`);
const toggle = (id) => byId(`module-toggle-${id}`);

async function openModules() {
  await byId("open-settings").click();
  await byId("settings-back").waitForDisplayed({ timeout: 20_000 });
  await byId("settings-section-Modules").click();
  // A lista vem de `get_modules`: o 1º toggle só aparece depois da leitura.
  await toggle("alertas").waitForDisplayed({ timeout: 20_000 });
}

async function closeSettings() {
  await byId("settings-back").click();
  await byId("nav-home").waitForDisplayed({ timeout: 20_000 });
}

async function waitStatus(id, expected) {
  await waitForText(status(id), (text) => text === expected, `${id} deveria ficar "${expected}"`);
}

// `data-state` da aba não serve (o `TooltipTrigger` do App o sobrescreve com "closed"); `aria-selected` fica.
const isActiveTab = async (id) => (await byId(id).getAttribute("aria-selected")) === "true";

const gone = async (id) => {
  await byId(id).waitForExist({ reverse: true, timeout: 15_000 });
};

describe("Anchor — Settings → Modules", () => {
  it("lista o núcleo fixo, os opcionais ligados, o wallet viewer só informativo e o Sync indisponível", async () => {
    await enterWorkspace(WORKSPACE);
    expect(storedModules()).toBe(ALL_ON);
    await openModules();

    for (const id of ["teses", "carteira"]) {
      expect(await textOf(status(id))).toBe("always on");
      expect(await toggle(id).isExisting()).toBe(false);
    }
    for (const id of ["financas", "importacao", "alertas"]) {
      expect(await textOf(status(id))).toBe("On");
    }
    expect(await toggle("importacao").isEnabled()).toBe(true);
    expect(await toggle("alertas").isEnabled()).toBe(true);
    // Finanças tem toggle, mas fica travada enquanto a Importação está ligada (caso 3).
    expect(await toggle("financas").isExisting()).toBe(true);
    expect(await toggle("financas").isEnabled()).toBe(false);
    expect(await textOf(status("wallet_viewer"))).toBe("Off");
    expect(await toggle("wallet_viewer").isExisting()).toBe(false);
    // O backup vem desligado e liga pelo Settings, como Alertas.
    expect(await textOf(status("backup"))).toBe("Off");
    expect(await toggle("backup").isEnabled()).toBe(true);
    expect(await textOf(status("sync"))).toBe("coming soon");
    expect(await toggle("sync").isExisting()).toBe(false);
  });

  it("desligar os Alertas esconde a aba na mesma sessão e religar a traz de volta", async () => {
    await reopen({ alertas: true, financas: true, importacao: true });
    // Premissa: a aba Alerts existe antes de desligar.
    await byId("nav-alerts").waitForDisplayed({ timeout: 15_000 });
    await openModules();

    await clickCentered(toggle("alertas"));
    await waitStatus("alertas", "Off");
    expect(storedModules()).toBe("alertas=0,backup=0,financas=1,importacao=1,wallet_viewer=0");
    await closeSettings();
    await byId("nav-portfolio").waitForDisplayed({ timeout: 10_000 });
    await gone("nav-alerts");

    await openModules();
    await clickCentered(toggle("alertas"));
    await waitStatus("alertas", "On");
    expect(storedModules()).toBe(ALL_ON);
    await closeSettings();
    await byId("nav-alerts").waitForDisplayed({ timeout: 15_000 });
  });

  it("com a Importação ligada o toggle de Finanças fica desabilitado com a dica; desligada a Importação, Finanças desliga", async () => {
    await reopen({ alertas: true, financas: true, importacao: true });
    // Premissa: a aba Finanças existe antes de desligar.
    await byId("nav-finances").waitForDisplayed({ timeout: 15_000 });
    await openModules();

    // Premissa: a Importação está ligada e tem toggle; só Finanças fica travada.
    expect(await toggle("importacao").isEnabled()).toBe(true);
    expect(await toggle("financas").isEnabled()).toBe(false);
    await byId("module-hint-financas").waitForDisplayed({ timeout: 5_000 });
    expect(storedModules()).toBe(ALL_ON);

    await clickCentered(toggle("importacao"));
    await waitStatus("importacao", "Off");
    await toggle("financas").waitForEnabled({ timeout: 10_000 });
    await gone("module-hint-financas");

    await clickCentered(toggle("financas"));
    await waitStatus("financas", "Off");
    expect(storedModules()).toBe("alertas=1,backup=0,financas=0,importacao=0,wallet_viewer=0");
    await closeSettings();
    await byId("nav-portfolio").waitForDisplayed({ timeout: 10_000 });
    await gone("nav-finances");
  });

  it("ligar a Importação com Finanças desligada liga Finanças junto", async () => {
    await reopen({ alertas: true, financas: false, importacao: false });
    // Premissa: com Finanças desligada a aba não existe (a de Alertas, ligada, aparece).
    await byId("nav-alerts").waitForDisplayed({ timeout: 15_000 });
    await gone("nav-finances");
    await openModules();
    expect(await textOf(status("financas"))).toBe("Off");

    await clickCentered(toggle("importacao"));
    await waitStatus("importacao", "On");
    await waitStatus("financas", "On");
    expect(storedModules()).toBe(ALL_ON);
    await closeSettings();
    await byId("nav-finances").waitForDisplayed({ timeout: 15_000 });
  });

  it("estando na aba Alerts, desligar e religar os Alertas em Settings volta à Home, não à aba", async () => {
    await reopen({ alertas: true, financas: true, importacao: true });
    await byId("nav-alerts").click();
    // Premissa: a aba Alerts é a ativa antes de abrir Settings.
    await browser.waitUntil(() => isActiveTab("nav-alerts"), {
      timeout: 10_000,
      timeoutMsg: "a aba Alerts deveria estar ativa",
    });

    await openModules();
    await clickCentered(toggle("alertas"));
    await waitStatus("alertas", "Off");
    await clickCentered(toggle("alertas"));
    await waitStatus("alertas", "On");
    await closeSettings();

    await byId("nav-alerts").waitForDisplayed({ timeout: 15_000 });
    expect(await isActiveTab("nav-home")).toBe(true);
    expect(await isActiveTab("nav-alerts")).toBe(false);
  });

  it("ligar o wallet viewer na seção Wallet viewer muda a linha informativa para On", async () => {
    await reopen({ alertas: true, financas: true, importacao: true });
    await openModules();
    expect(await textOf(status("wallet_viewer"))).toBe("Off");

    await byId("settings-section-Wallet viewer").click();
    await byId("wallet-viewer-toggle").waitForDisplayed({ timeout: 20_000 });
    await clickCentered(byId("wallet-viewer-toggle"));
    await waitForText(byId("wallet-viewer-status"), (text) => text === "On", "o módulo deveria ligar");

    await byId("settings-section-Modules").click();
    await toggle("alertas").waitForDisplayed({ timeout: 20_000 });
    await waitStatus("wallet_viewer", "On");
    expect(storedModules()).toBe("alertas=1,backup=0,financas=1,importacao=1,wallet_viewer=1");
  });
});
