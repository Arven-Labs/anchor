import { $, browser } from "@wdio/globals";
import { byId, enterWorkspace, sql } from "./helpers.mjs";

// MEDIÇÃO DESCARTÁVEL (P37 h, NÃO MESCLAR): o que o campo "Monthly limit" (`type="number"`) faz com "1e400" no
// WebKitGTK do CI (tauri-driver, Ubuntu 24.04), no criar e no editar. O teste final falha de propósito, com a
// tabela na mensagem: o log do job verde não mostra nada.

const rows = [];
const note = (label, value) => rows.push(`${label} = ${JSON.stringify(value)}`);

async function settle() {
  await browser.pause(3000);
}

describe("medição do limite 1e400", () => {
  it("criar com 1e400 no limite", async () => {
    await enterWorkspace("E2E Limite 1e400");
    await byId("nav-finances").click();
    await byId("finances-tab-transactions").click();
    await byId("category-manage").click();
    await byId("category-name").waitForDisplayed({ timeout: 20_000 });

    const limit = await $('form input[type="number"]');
    await byId("category-name").setValue("Criada");
    await limit.setValue("1e400");
    await settle();
    note("criar: valor do campo depois de digitar 1e400", await limit.getValue());
    note(
      "criar: validity.badInput / valueAsNumber",
      await browser.execute((el) => [el.validity.badInput, String(el.valueAsNumber)], limit),
    );
    await byId("category-add").click();
    await settle();
    note("criar: erro na tela", await byId("category-create-error").isExisting());
    note(
      "criar: linha gravada (nome|limite)",
      sql("SELECT nome || '|' || COALESCE(CAST(limite_mensal AS TEXT), 'NULL') FROM general_transaction_categories"),
    );
  });

  it("editar com 1e400 no limite", async () => {
    // O criar não gravou nada (o formulário foi barrado pelo navegador): semeia a linha com limite 10.
    const workspace = sql("SELECT id FROM workspace WHERE name = 'E2E Limite 1e400'");
    sql(
      "INSERT INTO general_transaction_categories (workspace_id, nome, limite_mensal, created_at) " +
        `VALUES (${workspace}, 'Criada', 10, '2026-01-01T00:00:00Z')`,
    );
    // A lista só relê quando o diálogo reabre.
    await browser.keys("Escape");
    await settle();
    await byId("category-manage").click();
    await byId("category-row-edit-Criada").waitForDisplayed({ timeout: 20_000 });
    await byId("category-row-edit-Criada").click();
    const edit = await $('tr input[type="number"]');
    await edit.setValue("1e400");
    await settle();
    note("editar: valor do campo depois de digitar 1e400", await edit.getValue());
    await byId("category-edit-save").click();
    await settle();
    note("editar: erro na tela", await byId("category-update-error").isExisting());
    note(
      "editar: linha gravada (nome|limite)",
      sql("SELECT nome || '|' || COALESCE(CAST(limite_mensal AS TEXT), 'NULL') FROM general_transaction_categories"),
    );
  });

  it("imprime a tabela (falha de propósito)", () => {
    throw new Error(`MEDICAO limite 1e400\n${rows.join("\n")}`);
  });
});
