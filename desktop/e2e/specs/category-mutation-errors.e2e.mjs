import { browser } from "@wdio/globals";
import { byId, enterWorkspace, sql, textOf, waitForText } from "./helpers.mjs";

// P31 (a): os erros do criar, do renomear e do apagar categoria somem quando a pessoa faz outra ação ou fecha o
// diálogo, e o erro do apagar aparece. O diálogo fica aberto entre os `it`, então depois da 1ª falha os seguintes
// caem em cascata: só a 1ª na ordem do log é atribuível.

const CREATE_ERROR = "category-create-error";
const UPDATE_ERROR = "category-update-error";
const DELETE_ERROR = "category-delete-error";
// Texto do gatilho SQLite que faz o DELETE de "Lazer" falhar de verdade (o app o devolve dentro da mensagem do erro).
const DELETE_BLOCKED = "delete blocked by test";

async function errorIsGone(testid, message) {
  await browser.waitUntil(async () => !(await byId(testid).isExisting()), { timeoutMsg: message });
}

async function openDialog() {
  await byId("category-manage").click();
  await byId("category-row-edit-Mercado").waitForDisplayed({ timeout: 20_000 });
}

async function closeDialogWithEscape() {
  await browser.keys("Escape");
  await browser.waitUntil(async () => !(await byId("category-name").isDisplayed()), {
    timeoutMsg: "o diálogo deveria fechar com Escape",
  });
}

async function typeInCreateField(nome) {
  await byId("category-name").setValue(nome);
  // O campo é controlado pelo React: confere o que ficou digitado antes de seguir.
  await browser.waitUntil(async () => (await byId("category-name").getValue()) === nome, {
    timeoutMsg: `o campo de nome deveria ficar com ${nome}`,
  });
}

// Criar "Mercado" de novo é recusado (nome repetido, P24) e o erro do criar aparece, conferido pelo texto: um erro
// que nunca apareceu deixaria o "sumiu" dos testes abaixo verde sem provar nada.
async function createMercadoAndGetRefused() {
  await typeInCreateField("Mercado");
  await byId("category-add").click();
  await byId(CREATE_ERROR).waitForDisplayed({ timeout: 20_000 });
  await waitForText(
    byId(CREATE_ERROR),
    (text) => text.includes("already exists"),
    "o erro de nome repetido deveria aparecer ao criar Mercado de novo",
  );
}

// Edita "Lazer" para o nome de "Mercado" e salva: o renomear é recusado e o erro do renomear aparece.
async function renameLazerToMercadoAndGetRefused() {
  await byId("category-row-edit-Lazer").click();
  await byId("category-edit-name").setValue("Mercado");
  await browser.waitUntil(async () => (await byId("category-edit-name").getValue()) === "Mercado", {
    timeoutMsg: "o campo de edição deveria ficar com o nome Mercado",
  });
  await byId("category-edit-save").click();
  await byId(UPDATE_ERROR).waitForDisplayed({ timeout: 20_000 });
  await waitForText(
    byId(UPDATE_ERROR),
    (text) => text.includes("already exists"),
    "o erro de nome repetido deveria aparecer ao renomear Lazer para Mercado",
  );
}

// Arma o Delete de "Lazer" e confirma: o gatilho faz o DELETE falhar, e o erro do apagar aparece.
async function deleteLazerAndGetRefused() {
  await byId("category-row-delete-Lazer").click();
  await waitForText(
    byId("category-row-delete-Lazer"),
    (text) => text === "Confirm?",
    "o Delete de Lazer deveria virar Confirm?",
  );
  await byId("category-row-delete-Lazer").click();
  await byId(DELETE_ERROR).waitForDisplayed({ timeout: 20_000 });
  await waitForText(
    byId(DELETE_ERROR),
    (text) => text.includes(DELETE_BLOCKED),
    "o erro do apagar deveria trazer o texto do gatilho",
  );
}

describe("Anchor — erros de criar, renomear e apagar categoria, de ponta a ponta", () => {
  // Cada spec roda num app e num banco novos.
  it("semeia Mercado e Lazer, instala o gatilho que bloqueia apagar Lazer e abre o gerenciador", async () => {
    await enterWorkspace("E2E Category Errors");
    const workspace = sql("SELECT id FROM workspace WHERE name = 'E2E Category Errors'");
    for (const nome of ["Mercado", "Lazer"]) {
      sql(
        "INSERT INTO general_transaction_categories (workspace_id, nome, created_at) " +
          `VALUES (${workspace}, '${nome}', '2026-01-01T00:00:00Z')`,
      );
    }
    sql(
      "CREATE TRIGGER block_lazer_delete BEFORE DELETE ON general_transaction_categories " +
        "WHEN OLD.nome = 'Lazer' " +
        `BEGIN SELECT RAISE(ABORT, '${DELETE_BLOCKED}'); END`,
    );
    await byId("nav-finances").click();
    await byId("finances-tab-transactions").click();
    await openDialog();
  });

  it("criar um nome repetido mostra o erro do criar", async () => {
    await createMercadoAndGetRefused();
  });

  it("digitar no campo de nome apaga o erro do criar", async () => {
    await typeInCreateField("Rascunho");
    await errorIsGone(CREATE_ERROR, "o erro do criar deveria sumir ao digitar no campo de nome");
  });

  it("começar a editar uma linha apaga o erro do criar", async () => {
    await createMercadoAndGetRefused();
    await byId("category-row-edit-Lazer").click();
    await errorIsGone(CREATE_ERROR, "o erro do criar deveria sumir ao começar a editar");
    await byId("category-edit-cancel").click();
    await byId("category-row-edit-Lazer").waitForDisplayed({ timeout: 20_000 });
  });

  it("armar o Delete de uma linha apaga o erro do criar", async () => {
    await createMercadoAndGetRefused();
    await byId("category-row-delete-Mercado").click();
    await errorIsGone(CREATE_ERROR, "o erro do criar deveria sumir ao armar o Delete");
    await byId("category-delete-cancel").click();
  });

  it("criar com sucesso com o erro do criar na tela: o erro some e a categoria entra na lista", async () => {
    // O campo continua com "Mercado" (sem digitar, o `onChange` não atua). Apaga o "Mercado" do banco por fora: o
    // mesmo Add agora é aceito e recria a categoria. Não prova o `mutate()` do TanStack (isso foi lido no código-fonte).
    await createMercadoAndGetRefused();
    const workspace = sql("SELECT id FROM workspace WHERE name = 'E2E Category Errors'");
    sql(`DELETE FROM general_transaction_categories WHERE workspace_id = ${workspace} AND nome = 'Mercado'`);
    await byId("category-add").click();
    // A lista em cache ainda tem o "Mercado" velho: só o banco prova que o criar foi aceito.
    await browser.waitUntil(
      async () =>
        sql(`SELECT COUNT(*) FROM general_transaction_categories WHERE workspace_id = ${workspace} AND nome = 'Mercado'`) === "1",
      { timeoutMsg: "o Add deveria ter recriado a categoria Mercado" },
    );
    await errorIsGone(CREATE_ERROR, "o erro do criar deveria sumir depois de um criar com sucesso");
  });

  it("criar com sucesso apaga o erro do renomear", async () => {
    // O nome é digitado ANTES do erro: digitar depois limparia o erro pelo `onChange` e o clique em Add não provaria nada.
    await typeInCreateField("Compras");
    await renameLazerToMercadoAndGetRefused();
    await byId("category-add").click();
    await byId("category-row-edit-Compras").waitForDisplayed({ timeout: 20_000 });
    await errorIsGone(UPDATE_ERROR, "o erro do renomear deveria sumir depois de criar uma categoria");
    await byId("category-edit-cancel").click();
    await byId("category-row-edit-Lazer").waitForDisplayed({ timeout: 20_000 });
  });

  it("renomear com sucesso depois de um erro do renomear: o erro some e o nome novo entra no banco", async () => {
    // Caracterização (P31 e): o `mutate()` do TanStack constrói uma mutation nova, então o erro anterior some. Passa de
    // primeira; o que o teste prova é o fluxo inteiro (erro, correção do nome, Save), conferido pelo banco.
    const workspace = sql("SELECT id FROM workspace WHERE name = 'E2E Category Errors'");
    await byId("category-row-edit-Compras").click();
    await byId("category-edit-name").setValue("Mercado");
    await byId("category-edit-save").click();
    await byId(UPDATE_ERROR).waitForDisplayed({ timeout: 20_000 });
    await byId("category-edit-name").setValue("Mercearia");
    await browser.waitUntil(async () => (await byId("category-edit-name").getValue()) === "Mercearia", {
      timeoutMsg: "o campo de edição deveria ficar com o nome Mercearia",
    });
    await byId("category-edit-save").click();
    await browser.waitUntil(
      async () =>
        sql(`SELECT COUNT(*) FROM general_transaction_categories WHERE workspace_id = ${workspace} AND nome = 'Mercearia'`) === "1",
      { timeoutMsg: "o Save deveria ter gravado o nome Mercearia" },
    );
    await errorIsGone(UPDATE_ERROR, "o erro do renomear deveria sumir depois de um Save com sucesso");
    await byId("category-row-edit-Mercearia").waitForDisplayed({ timeout: 20_000 });
  });

  it("apagar uma categoria que o banco recusa mostra o erro do apagar e a categoria continua", async () => {
    await deleteLazerAndGetRefused();
    await byId("category-row-edit-Lazer").waitForDisplayed({ timeout: 20_000 });
    expect(await textOf(byId(DELETE_ERROR))).toContain(DELETE_BLOCKED);
  });

  it("o Cancel do apagar apaga o erro do apagar", async () => {
    // Exige antes que o erro exista: sem isso, "o erro sumiu" passa sobre um erro que nunca apareceu.
    await byId(DELETE_ERROR).waitForDisplayed({ timeout: 20_000 });
    // O Confirm? continua armado depois do erro (só um apagar com sucesso o desarma): o Cancel está na tela.
    await byId("category-delete-cancel").click();
    await errorIsGone(DELETE_ERROR, "o erro do apagar deveria sumir ao cancelar");
  });

  it("fechar e reabrir o diálogo apaga o erro do apagar", async () => {
    await deleteLazerAndGetRefused();
    await closeDialogWithEscape();
    await openDialog();
    await errorIsGone(DELETE_ERROR, "reabrir o diálogo não deveria encontrar o erro do apagar");
  });

  it("fechar e reabrir o diálogo apaga o erro do criar", async () => {
    await createMercadoAndGetRefused();
    await closeDialogWithEscape();
    await openDialog();
    await errorIsGone(CREATE_ERROR, "reabrir o diálogo não deveria encontrar o erro do criar");
  });

  it("fechar e reabrir o diálogo apaga o erro do renomear", async () => {
    await renameLazerToMercadoAndGetRefused();
    await closeDialogWithEscape();
    await openDialog();
    await errorIsGone(UPDATE_ERROR, "reabrir o diálogo não deveria encontrar o erro do renomear");
  });

  // P31 (d): fechar o diálogo descarta a edição em andamento. O `it` anterior deixa Lazer em edição (o diálogo fica
  // montado): cancela antes, para o cenário não depender do que ele deixou.
  it("fechar e reabrir o diálogo não deixa nenhuma linha em edição", async () => {
    if (await byId("category-edit-cancel").isExisting()) await byId("category-edit-cancel").click();
    await byId("category-row-edit-Lazer").click();
    await byId("category-edit-name").waitForDisplayed({ timeout: 20_000 });
    await closeDialogWithEscape();
    await openDialog();
    await byId("category-row-edit-Lazer").waitForDisplayed({ timeout: 20_000 });
    expect(await byId("category-edit-name").isExisting()).toBe(false);
  });
});
