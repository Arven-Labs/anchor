import { $, browser, expect } from "@wdio/globals";
import { byId, enterWorkspace, seedLossScenario, sql, storedModules } from "./helpers.mjs";

// P38, etapa 3 (ADR 0009) — com um módulo desligado, o front esconde o que o backend já recusa.
// O estado dos módulos vem de `app_modules`, semeada direto no banco; o app só lê no carregamento,
// então cada cenário recarrega a janela e reentra no Workspace. O primeiro caso é o controle: o
// padrão dos módulos (tudo ligado, menos o wallet viewer), que o onboarding grava num banco novo.
// Cada spec roda com app e banco novos (`wdio.conf.mjs`), então as linhas semeadas aqui não vazam.

const WORKSPACE = "E2E Modulos";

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

// A janela perde o estado do React ao recarregar: volta à escolha de Workspace.
async function reopen() {
  await browser.refresh();
  const button = await $(`//button[normalize-space(.)="${WORKSPACE}"]`);
  await button.waitForDisplayed({ timeout: 60_000 });
  await button.click();
  await byId("nav-home").waitForDisplayed({ timeout: 30_000 });
}

const gone = async (id) => {
  await byId(id).waitForExist({ reverse: true, timeout: 15_000 });
};

async function openDarf() {
  await byId("nav-portfolio").click();
  await byId("portfolio-tab-taxes").click();
  const darf = await $('//button[normalize-space(.)="DARF"]');
  await darf.waitForDisplayed({ timeout: 30_000 });
  await darf.click();
  await byId("darf-text").waitForDisplayed({ timeout: 10_000 });
}

// Finances → Accounts: espera a linha da conta semeada (premissa) e devolve o que só o módulo Importação mostra.
async function openAccounts() {
  await byId("nav-finances").click();
  await byId("finances-tab-accounts").click();
  await byId("account-reconcile").waitForDisplayed({ timeout: 30_000 });
}

async function openStatementImport() {
  await byId("nav-finances").click();
  await byId("finances-tab-transactions").click();
  // Premissa: o resto da aba (que não é da Importação) já renderizou.
  await byId("transfer-new").waitForDisplayed({ timeout: 30_000 });
}

async function openLedger() {
  await byId("nav-portfolio").click();
  await byId("portfolio-tab-ledger").click();
  await byId("export-csv").waitForDisplayed({ timeout: 30_000 });
}

async function closeDarf() {
  await browser.keys("Escape");
  await byId("darf-text").waitForDisplayed({ reverse: true, timeout: 10_000 });
  await byId("nav-home").click();
}

describe("Anchor — módulos desligados escondem o que o backend recusa", () => {
  it("com o padrão dos módulos, tudo aparece como antes (controle)", async () => {
    await enterWorkspace(WORKSPACE);
    // Premissa do controle: o que o onboarding gravou é o padrão do catálogo (tudo ligado, menos o wallet viewer).
    expect(storedModules()).toBe("alertas=1,backup=0,financas=1,importacao=1,wallet_viewer=0");
    seedLossScenario(WORKSPACE);
    const ivvb = sql("SELECT id FROM assets WHERE ticker = 'IVVB11'");
    const portfolio = sql("SELECT id FROM portfolio WHERE name = 'Main'");
    // Vende os 10 IVVB11 a R$ 450: lucro de 1.500, compensa o prejuízo de 1.000 e tributa 500 (DARF de R$ 75).
    sql(
      "INSERT INTO transactions (portfolio_id, asset_id, transaction_type, quantity, unit_price, total_value, fee, transaction_date, created_at) " +
        `VALUES (${portfolio}, ${ivvb}, 'venda', 10, 450, 4500, 0, '2026-01-25', '2026-01-25T00:00:00Z')`,
    );
    // Uma conta com estimativa automática de rendimento: o botão "Estimate yield" e o selo são da Importação.
    sql(
      "INSERT INTO bank_accounts (workspace_id, nome, titular, currency, auto_yield_pct_of_cdi, created_at) " +
        `VALUES ((SELECT id FROM workspace WHERE name = '${WORKSPACE}'), 'Cdb Porquinho', 'Test holder', 'BRL', 1.0, '2026-01-01T00:00:00Z')`,
    );
    await reopen();

    await byId("nav-finances").waitForDisplayed({ timeout: 10_000 });
    await byId("nav-alerts").waitForDisplayed({ timeout: 10_000 });
    await byId("net-worth-widget").waitForExist({ timeout: 30_000 });

    await byId("nav-pending").click();
    await byId("statement-pending").waitForDisplayed({ timeout: 30_000 });
    await byId("pending-items").waitForDisplayed({ timeout: 30_000 });
    await byId("dividend-pending").waitForDisplayed({ timeout: 30_000 });

    await openDarf();
    await byId("darf-mark-paid-form").waitForDisplayed({ timeout: 10_000 });
    await closeDarf();

    await openAccounts();
    await byId("account-estimate").waitForDisplayed({ timeout: 10_000 });
    await byId("account-auto-yield-badge").waitForDisplayed({ timeout: 10_000 });
    await openStatementImport();
    await byId("statement-import-panel").waitForDisplayed({ timeout: 10_000 });

    await openLedger();
    await byId("import-anchor_csv").waitForDisplayed({ timeout: 10_000 });
  });

  it("com Alertas desligado, a aba Alerts some e as outras ficam", async () => {
    setModules({ alertas: false, financas: true, importacao: true });
    await reopen();

    for (const tab of ["nav-home", "nav-lookup", "nav-portfolio", "nav-finances", "nav-pending"]) {
      await byId(tab).waitForDisplayed({ timeout: 10_000 });
    }
    await gone("nav-alerts");
  });

  it("com Importação desligada, o Pending mostra só os proventos", async () => {
    setModules({ alertas: true, financas: true, importacao: false });
    await reopen();

    await byId("nav-pending").click();
    await byId("dividend-pending").waitForDisplayed({ timeout: 30_000 });
    await gone("statement-pending");
    await gone("pending-items");
    await byId("nav-alerts").waitForDisplayed({ timeout: 10_000 });

    // Finanças segue ligada: a conta aparece, mas a estimativa de rendimento (Importação) some.
    await openAccounts();
    await gone("account-estimate");
    await gone("account-auto-yield-badge");
    await openStatementImport();
    await gone("statement-import-panel");

    // No Ledger, exportar continua (o backend isenta) e importar some.
    await openLedger();
    await gone("import-anchor_csv");
  });

  it("com Finanças desligada, somem a aba, o widget de patrimônio e o formulário de DARF pago", async () => {
    setModules({ alertas: true, financas: false, importacao: false });
    await reopen();

    await byId("nav-home").waitForDisplayed({ timeout: 10_000 });
    // Premissa: a grade da Home já carregou (outro widget visível por padrão existe); sem isso o
    // `gone` passaria antes de o widget de patrimônio ter a chance de nascer.
    await byId("losses-widget").waitForExist({ timeout: 30_000 });
    await gone("nav-finances");
    await gone("net-worth-widget");

    await openDarf();
    // O texto do DARF continua (não depende do módulo); marcar como pago grava em Finanças e fica de fora.
    await gone("darf-mark-paid-form");
    await closeDarf();
  });
});
