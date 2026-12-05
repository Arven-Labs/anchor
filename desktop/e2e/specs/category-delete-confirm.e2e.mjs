import { browser } from "@wdio/globals";
import { byId, enterWorkspace, sql, textOf, waitForText } from "./helpers.mjs";

// P32 (d) e (e): o "Confirm?" do apagar categoria não sobrevive a fechar o diálogo nem a começar a editar outra
// linha, tem um Cancel, e o aviso de Taxes/Fees diz que o custo de transferência deixa de ser editável. O diálogo
// fica aberto entre os `it`, então depois da 1ª falha os seguintes caem em cascata: só a 1ª na ordem do log é
// atribuível.

// Frase que só as categorias Taxes e Fees levam (copiada do texto do aviso em CategoryManagerDialog.tsx).
const COSTS_NOT_EDITABLE = "will also stop being editable";

const deleteButton = (nome) => byId(`category-row-delete-${nome}`);

async function waitForDeleteLabel(nome, label, message) {
  await waitForText(deleteButton(nome), (text) => text === label, message);
}

async function warningIsGone(message) {
  await browser.waitUntil(async () => !(await byId("category-delete-warning").isExisting()), { timeoutMsg: message });
}

async function openDialog() {
  await byId("category-manage").click();
  await byId("category-row-edit-Mercado").waitForDisplayed({ timeout: 20_000 });
}

describe("Anchor — confirmação do apagar categoria, de ponta a ponta", () => {
  // Cada spec roda num app e num banco novos.
  it("semeia 3 categorias (Mercado e Taxes com 1 lançamento, Lazer sem) e abre o gerenciador", async () => {
    await enterWorkspace("E2E Category Delete");
    // O banco é semeado antes de abrir a aba, para a 1ª leitura da lista já trazer as contagens.
    const workspace = sql("SELECT id FROM workspace WHERE name = 'E2E Category Delete'");
    sql(
      "INSERT INTO bank_accounts (workspace_id, nome, titular, currency, created_at) " +
        `VALUES (${workspace}, 'Nubank', 'Test holder', 'BRL', '2026-01-01T00:00:00Z')`,
    );
    const account = sql(`SELECT id FROM bank_accounts WHERE workspace_id = ${workspace}`);
    // "taxes" (minúscula) prova que a regra é pelo nome exato, como `costKindOf` e o backend.
    for (const nome of ["Mercado", "Taxes", "Fees", "taxes", "Lazer"]) {
      sql(
        "INSERT INTO general_transaction_categories (workspace_id, nome, created_at) " +
          `VALUES (${workspace}, '${nome}', '2026-01-01T00:00:00Z')`,
      );
    }
    for (const nome of ["Mercado", "Taxes", "Fees", "taxes"]) {
      const category = sql(
        `SELECT id FROM general_transaction_categories WHERE workspace_id = ${workspace} AND nome = '${nome}'`,
      );
      sql(
        "INSERT INTO general_transactions (workspace_id, bank_account_id, transaction_type, category_id, valor, transaction_date, created_at) " +
          `VALUES (${workspace}, ${account}, 'despesa', ${category}, 10, '2026-01-02', '2026-01-02T00:00:00Z')`,
      );
    }
    await byId("nav-finances").click();
    await byId("finances-tab-transactions").click();
    await openDialog();
  });

  it("apagar uma categoria comum arma o Confirm? e o aviso não fala de custo de transferência", async () => {
    await deleteButton("Mercado").click();
    await waitForDeleteLabel("Mercado", "Confirm?", "o Delete de Mercado deveria virar Confirm?");
    await byId("category-delete-warning").waitForDisplayed({ timeout: 20_000 });
    const warning = await textOf(byId("category-delete-warning"));
    expect(warning).toContain("1 transaction");
    expect(warning).not.toContain(COSTS_NOT_EDITABLE);
    // A junção das frases (o espaço do JSX) é a parte mais frágil do texto.
    expect(warning).toContain("without a category. This can't be undone");
  });

  it("o Cancel desarma o Confirm? e a categoria continua na lista", async () => {
    await byId("category-delete-cancel").click();
    await waitForDeleteLabel("Mercado", "Delete", "o Cancel deveria voltar o botão para Delete");
    await warningIsGone("o aviso deveria sumir ao cancelar");
    await byId("category-row-edit-Mercado").waitForDisplayed({ timeout: 20_000 });
  });

  it("fechar e reabrir o diálogo não deixa o Confirm? armado", async () => {
    await deleteButton("Mercado").click();
    await waitForDeleteLabel("Mercado", "Confirm?", "o Delete de Mercado deveria virar Confirm? antes de fechar");
    await browser.keys("Escape");
    await browser.waitUntil(async () => !(await byId("category-name").isDisplayed()), {
      timeoutMsg: "o diálogo deveria fechar com Escape",
    });
    await openDialog();
    await waitForDeleteLabel("Mercado", "Delete", "reabrir o diálogo deveria encontrar o botão em Delete");
  });

  it("começar a editar outra categoria desarma o Confirm?", async () => {
    await deleteButton("Mercado").click();
    await waitForDeleteLabel("Mercado", "Confirm?", "o Delete de Mercado deveria virar Confirm? antes de editar");
    await byId("category-row-edit-Lazer").click();
    await waitForDeleteLabel("Mercado", "Delete", "editar outra linha deveria desarmar o Confirm?");
    await byId("category-edit-cancel").click();
    await byId("category-row-edit-Lazer").waitForDisplayed({ timeout: 20_000 });
  });

  // O lançamento semeado é uma despesa comum, não um custo de transferência: o que se confere aqui é o TEXTO do
  // aviso. O efeito (o custo sem categoria não se edita) é provado no backend, em `flow_tests.rs`.
  for (const nome of ["Taxes", "Fees"]) {
    it(`o aviso de ${nome} diz que o custo de transferência deixa de ser editável`, async () => {
      await deleteButton(nome).click();
      await waitForDeleteLabel(nome, "Confirm?", `o Delete de ${nome} deveria virar Confirm?`);
      await byId("category-delete-warning").waitForDisplayed({ timeout: 20_000 });
      await waitForText(
        byId("category-delete-warning"),
        (text) =>
          text.includes("1 transaction") &&
          text.includes(`without a category. Any transfer costs (IOF, fees) among them ${COSTS_NOT_EDITABLE}. This can't be undone`),
        `o aviso de ${nome} deveria contar o lançamento e dizer que o custo deixa de ser editável`,
      );
      await byId("category-delete-cancel").click();
      await warningIsGone("o aviso deveria sumir ao cancelar");
    });
  }

  it("o nome é exato: taxes (minúscula) não leva a frase", async () => {
    await deleteButton("taxes").click();
    await waitForDeleteLabel("taxes", "Confirm?", "o Delete de taxes deveria virar Confirm?");
    await byId("category-delete-warning").waitForDisplayed({ timeout: 20_000 });
    const warning = await textOf(byId("category-delete-warning"));
    expect(warning).toContain("1 transaction");
    expect(warning).not.toContain(COSTS_NOT_EDITABLE);
    await byId("category-delete-cancel").click();
    await warningIsGone("o aviso deveria sumir ao cancelar");
  });
});
