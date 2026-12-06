import { $, $$, browser } from "@wdio/globals";
import { byId, enterWorkspace, sql, waitForText } from "./helpers.mjs";

// P31 (b), parte Bank: o erro de salvar, do toggle "Already in Portfolio" e de apagar conta aparece NA LINHA da conta e
// some quando a pessoa segue em frente (Cancel, editar outra conta, armar outro Delete, outra ação), um erro por vez.
// A tela fica aberta entre os `it`, então depois da 1ª falha os seguintes caem em cascata: só a 1ª na ordem do log é
// atribuível.
//
// Nada na tela provoca erro de conta (a moeda de conta em uso nem é editável, e o apagar é em cascata), então três
// gatilhos SQLite fazem a escrita falhar de verdade.
const UPDATE_BLOCKED = "update blocked by test";
const DELETE_BLOCKED = "delete blocked by test";
const UPDATE_ERROR = "account-update-error";
const DELETE_ERROR = "account-delete-error";

let accountA; // Nubank, titular "Me"
let accountB; // Caixa, a que o gatilho impede de apagar

const row = (id) => `[data-testid="account-row-${id}"]`;

// O erro mora numa linha logo abaixo da conta dele: o seletor `+ tr` prova que está sob a conta certa.
const errorUnder = (id, testid) => $(`${row(id)} + tr [data-testid="${testid}"]`);

async function errorsOf(testid) {
  return Array.from(await $$(`[data-testid="${testid}"]`));
}

async function errorIsGone(testid, message) {
  await browser.waitUntil(async () => (await errorsOf(testid)).length === 0, { timeoutMsg: message });
}

async function expectErrorUnder(id, testid, fragment) {
  await errorUnder(id, testid).waitForDisplayed({ timeout: 20_000 });
  await waitForText(errorUnder(id, testid), (text) => text.includes(fragment), `o erro sob a conta ${id} deveria dizer ${fragment}`);
  // Um erro só, e é o desta conta: o de outra conta não aparece em lugar nenhum.
  const all = await errorsOf(testid);
  if (all.length !== 1) throw new Error(`deveria haver 1 ${testid} na tela, e há ${all.length}`);
}

async function typeIn(testid, value) {
  await byId(testid).setValue(value);
  await browser.waitUntil(async () => (await byId(testid).getValue()) === value, {
    timeoutMsg: `o campo ${testid} deveria ficar com ${value}`,
  });
}

// Edita A com o titular "Blocked" e salva: o gatilho recusa e o erro do Save aparece sob A. A continua em edição.
async function saveABlockedAndGetRefused() {
  await byId(`account-edit-${accountA}`).click();
  await typeIn("account-edit-holder", "Blocked");
  await byId("account-edit-save").click();
  await expectErrorUnder(accountA, UPDATE_ERROR, UPDATE_BLOCKED);
}

async function toggleMirrored(id) {
  await $(`${row(id)} [data-testid="account-mirrored-toggle"]`).click();
}

describe("Anchor — erros de salvar, do toggle e de apagar conta, de ponta a ponta", () => {
  // Cada spec roda num app e num banco novos.
  it("semeia as contas Nubank e Caixa, instala os gatilhos e abre a lista de contas", async () => {
    await enterWorkspace("E2E Bank Errors");
    const workspace = sql("SELECT id FROM workspace WHERE name = 'E2E Bank Errors'");
    for (const [nome, titular] of [
      ["Nubank", "Me"],
      ["Caixa", "Me"],
    ]) {
      sql(
        "INSERT INTO bank_accounts (workspace_id, nome, titular, currency, created_at) " +
          `VALUES (${workspace}, '${nome}', '${titular}', 'BRL', '2026-01-01T00:00:00Z')`,
      );
    }
    accountA = sql(`SELECT id FROM bank_accounts WHERE workspace_id = ${workspace} AND nome = 'Nubank'`);
    accountB = sql(`SELECT id FROM bank_accounts WHERE workspace_id = ${workspace} AND nome = 'Caixa'`);
    sql(
      "CREATE TRIGGER block_account_update BEFORE UPDATE ON bank_accounts " +
        "WHEN NEW.titular = 'Blocked' OR NEW.mirrored_in_portfolio = 1 " +
        `BEGIN SELECT RAISE(ABORT, '${UPDATE_BLOCKED}'); END`,
    );
    sql(
      "CREATE TRIGGER block_account_delete BEFORE DELETE ON bank_accounts WHEN OLD.nome = 'Caixa' " +
        `BEGIN SELECT RAISE(ABORT, '${DELETE_BLOCKED}'); END`,
    );
    await byId("nav-finances").click();
    await byId("finances-tab-accounts").click();
    await byId(`account-edit-${accountA}`).waitForDisplayed({ timeout: 20_000 });
  });

  it("salvar uma conta que o banco recusa mostra o erro sob a conta, e só nela", async () => {
    await saveABlockedAndGetRefused();
  });

  it("o Cancel apaga o erro do Save", async () => {
    // Exige antes que o erro exista: sem isso, "o erro sumiu" passa sobre um erro que nunca apareceu.
    await expectErrorUnder(accountA, UPDATE_ERROR, UPDATE_BLOCKED);
    await byId("account-edit-cancel").click();
    await errorIsGone(UPDATE_ERROR, "o erro deveria sumir ao cancelar a edição");
    await byId(`account-edit-${accountA}`).waitForDisplayed({ timeout: 20_000 });
  });

  it("começar a editar outra conta apaga o erro do Save", async () => {
    await saveABlockedAndGetRefused();
    await byId(`account-edit-${accountB}`).click();
    await errorIsGone(UPDATE_ERROR, "o erro deveria sumir ao começar a editar a conta B");
    await byId("account-edit-holder").waitForDisplayed({ timeout: 20_000 });
    await byId("account-edit-cancel").click();
  });

  it("o toggle que o banco recusa mostra o erro sob a conta dele, não sob a outra", async () => {
    await toggleMirrored(accountB);
    await expectErrorUnder(accountB, UPDATE_ERROR, UPDATE_BLOCKED);
  });

  it("armar o Delete de uma conta apaga o erro do toggle", async () => {
    await expectErrorUnder(accountB, UPDATE_ERROR, UPDATE_BLOCKED);
    await byId(`account-delete-${accountB}`).click();
    await errorIsGone(UPDATE_ERROR, "o erro deveria sumir ao armar o Delete");
    await waitForText(byId(`account-delete-${accountB}`), (text) => text === "Confirm?", "o Delete de B deveria virar Confirm?");
  });

  it("apagar uma conta que o banco recusa mostra o erro sob a conta, e a conta continua", async () => {
    await byId(`account-delete-${accountB}`).click();
    await expectErrorUnder(accountB, DELETE_ERROR, DELETE_BLOCKED);
    await byId(`account-row-${accountB}`).waitForDisplayed({ timeout: 20_000 });
  });

  it("o toggle com o erro do apagar na tela troca um erro pelo outro", async () => {
    // Exige antes que o erro do apagar exista: sem isso, "sumiu" passa sobre um erro que nunca apareceu.
    await expectErrorUnder(accountB, DELETE_ERROR, DELETE_BLOCKED);
    await toggleMirrored(accountA);
    await expectErrorUnder(accountA, UPDATE_ERROR, UPDATE_BLOCKED);
    await errorIsGone(DELETE_ERROR, "o erro do apagar deveria sumir ao usar o toggle");
  });

  it("começar a editar uma conta apaga o erro do apagar", async () => {
    // B continua armada: o 2º clique confirma de novo e o gatilho recusa de novo.
    await byId(`account-delete-${accountB}`).click();
    await expectErrorUnder(accountB, DELETE_ERROR, DELETE_BLOCKED);
    await byId(`account-edit-${accountA}`).click();
    await errorIsGone(DELETE_ERROR, "o erro do apagar deveria sumir ao começar a editar");
    await byId("account-edit-cancel").click();
  });

  it("armar o Delete de outra conta apaga o erro do apagar", async () => {
    await byId(`account-delete-${accountB}`).click();
    await expectErrorUnder(accountB, DELETE_ERROR, DELETE_BLOCKED);
    await byId(`account-delete-${accountA}`).click();
    await errorIsGone(DELETE_ERROR, "o erro do apagar deveria sumir ao armar o Delete de A");
  });

  it("salvar com sucesso depois de um erro do Save: o erro some e o titular novo aparece", async () => {
    await saveABlockedAndGetRefused();
    await typeIn("account-edit-holder", "Ok");
    await byId("account-edit-save").click();
    await errorIsGone(UPDATE_ERROR, "o erro deveria sumir depois de um Save com sucesso");
    await waitForText(byId(`account-row-${accountA}`), (text) => text.includes("Ok"), "o titular novo deveria aparecer na linha de A");
  });

  // O Delete das outras contas continua clicável com A em edição: a ordem "editar A, depois o apagar de B falha" também
  // tem de deixar um erro só.
  it("salvar A com o erro do apagar de B na tela deixa só o erro do Save", async () => {
    await byId(`account-edit-${accountA}`).click();
    // B ficou armada nos testes anteriores só se foi a última a armar: arma e confirma sem depender disso.
    await byId(`account-delete-${accountB}`).click();
    if ((await errorsOf(DELETE_ERROR)).length === 0) await byId(`account-delete-${accountB}`).click();
    await expectErrorUnder(accountB, DELETE_ERROR, DELETE_BLOCKED);
    await typeIn("account-edit-holder", "Blocked");
    await byId("account-edit-save").click();
    await expectErrorUnder(accountA, UPDATE_ERROR, UPDATE_BLOCKED);
    await errorIsGone(DELETE_ERROR, "o erro do apagar de B deveria sumir ao salvar A");
  });

  it("cancelar a edição de A apaga o erro do apagar de B", async () => {
    // A continua em edição (o Save falhou). Apagar B falha de novo, e o Cancel de A tem de levar o erro do apagar.
    await byId(`account-delete-${accountB}`).click();
    if ((await errorsOf(DELETE_ERROR)).length === 0) await byId(`account-delete-${accountB}`).click();
    await expectErrorUnder(accountB, DELETE_ERROR, DELETE_BLOCKED);
    await byId("account-edit-cancel").click();
    await errorIsGone(DELETE_ERROR, "o erro do apagar deveria sumir ao cancelar a edição de A");
  });
});
