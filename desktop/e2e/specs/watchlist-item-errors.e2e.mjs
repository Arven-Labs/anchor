import { $, $$, browser } from "@wdio/globals";
import { byId, enterWorkspace, pickOption, sql, waitForText } from "./helpers.mjs";

// P31 (b), parte Watchlist 1/2 (itens): o erro de adicionar, salvar e remover item da watchlist aparece (o do add na
// tela, os de salvar e remover NA LINHA do item) e some quando a pessoa segue em frente (Cancel, editar outro item,
// armar outro Delete, adicionar, trocar de watchlist), um erro por vez. A tela fica aberta entre os `it`, então depois da
// 1ª falha os seguintes caem em cascata: só a 1ª na ordem do log é atribuível.
//
// O backend não valida nada e o erro só vem do banco, então três gatilhos SQLite fazem a escrita falhar de verdade.
const ADD_BLOCKED = "add blocked by test";
const UPDATE_BLOCKED = "update blocked by test";
const REMOVE_BLOCKED = "remove blocked by test";
const ADD_ERROR = "watchlist-item-add-error";
const UPDATE_ERROR = "watchlist-item-update-error";
const REMOVE_ERROR = "watchlist-item-remove-error";

let itemOne; // ABCD3, notas 'n1': o que se edita
let itemTwo; // EFGH3, notas 'locked': o que o gatilho impede de remover

const row = (id) => `[data-testid="watchlist-item-row-${id}"]`;

// O erro de salvar e de remover mora numa linha logo abaixo do item: o seletor `+ tr` prova que está sob o item certo.
const errorUnder = (id, testid) => $(`${row(id)} + tr [data-testid="${testid}"]`);

async function errorsOf(testid) {
  return Array.from(await $$(`[data-testid="${testid}"]`));
}

async function errorIsGone(testid, message) {
  await browser.waitUntil(async () => (await errorsOf(testid)).length === 0, { timeoutMsg: message });
}

async function expectOneError(element, testid, fragment, who) {
  await element.waitForDisplayed({ timeout: 20_000 });
  await waitForText(element, (text) => text.includes(fragment), `o erro de ${who} deveria dizer ${fragment}`);
  // Um erro só, e é o deste item: o de outro item não aparece em lugar nenhum.
  const all = await errorsOf(testid);
  if (all.length !== 1) throw new Error(`deveria haver 1 ${testid} na tela, e há ${all.length}`);
}

const expectErrorUnder = (id, testid, fragment) => expectOneError(errorUnder(id, testid), testid, fragment, `o item ${id}`);
const expectAddError = () => expectOneError(byId(ADD_ERROR), ADD_ERROR, ADD_BLOCKED, "adicionar");

async function typeIn(testid, value) {
  await byId(testid).setValue(value);
  await browser.waitUntil(async () => (await byId(testid).getValue()) === value, {
    timeoutMsg: `o campo ${testid} deveria ficar com ${value}`,
  });
}

// Edita o item 1 com as notas 'Blocked' e salva: o gatilho recusa e o erro do Save aparece sob ele. Ele continua em edição.
async function saveOneBlockedAndGetRefused() {
  await byId(`watchlist-item-edit-${itemOne}`).click();
  await typeIn("watchlist-edit-notes", "Blocked");
  await byId("watchlist-edit-save").click();
  await expectErrorUnder(itemOne, UPDATE_ERROR, UPDATE_BLOCKED);
}

describe("Anchor — erros de adicionar, salvar e remover item da watchlist, de ponta a ponta", () => {
  // Cada spec roda num app e num banco novos.
  it("semeia a carteira, os ativos e as watchlists, instala os gatilhos e abre a Lista 1", async () => {
    await enterWorkspace("E2E Watchlist Errors");
    const workspace = sql("SELECT id FROM workspace WHERE name = 'E2E Watchlist Errors'");
    sql(`INSERT INTO portfolio (workspace_id, name, created_at) VALUES (${workspace}, 'Main', '2026-01-01T00:00:00Z')`);
    for (const ticker of ["ABCD3", "EFGH3"]) {
      sql(
        "INSERT INTO assets (ticker, name, asset_class, currency, exposure_type, exposure_value, created_at) " +
          `VALUES ('${ticker}', '${ticker}', 'etf_br', 'BRL', 'pais', 'BR', '2026-01-01T00:00:00Z')`,
      );
    }
    for (const name of ["Lista 1", "Lista 2"]) {
      sql(`INSERT INTO watchlists (workspace_id, name, created_at) VALUES (${workspace}, '${name}', '2026-01-01T00:00:00Z')`);
    }
    const lista1 = sql(`SELECT id FROM watchlists WHERE workspace_id = ${workspace} AND name = 'Lista 1'`);
    for (const [ticker, notes] of [
      ["ABCD3", "n1"],
      ["EFGH3", "locked"],
    ]) {
      const asset = sql(`SELECT id FROM assets WHERE ticker = '${ticker}'`);
      sql(
        "INSERT INTO watchlist_items (watchlist_id, asset_id, notes, created_at) " +
          `VALUES (${lista1}, ${asset}, '${notes}', '2026-01-01T00:00:00Z')`,
      );
    }
    itemOne = sql(`SELECT id FROM watchlist_items WHERE watchlist_id = ${lista1} AND notes = 'n1'`);
    itemTwo = sql(`SELECT id FROM watchlist_items WHERE watchlist_id = ${lista1} AND notes = 'locked'`);
    sql(
      "CREATE TRIGGER block_item_add BEFORE INSERT ON watchlist_items WHEN NEW.notes = 'Blocked' " +
        `BEGIN SELECT RAISE(ABORT, '${ADD_BLOCKED}'); END`,
    );
    sql(
      "CREATE TRIGGER block_item_update BEFORE UPDATE ON watchlist_items WHEN NEW.notes = 'Blocked' " +
        `BEGIN SELECT RAISE(ABORT, '${UPDATE_BLOCKED}'); END`,
    );
    sql(
      "CREATE TRIGGER block_item_remove BEFORE DELETE ON watchlist_items WHEN OLD.notes = 'locked' " +
        `BEGIN SELECT RAISE(ABORT, '${REMOVE_BLOCKED}'); END`,
    );
    await byId("nav-portfolio").click();
    await byId("portfolio-tab-watchlists").click();
    await pickOption(byId("watchlist-select"), "Lista 1");
    await byId(`watchlist-item-edit-${itemOne}`).waitForDisplayed({ timeout: 20_000 });
  });

  it("adicionar um item que o banco recusa mostra o erro do add", async () => {
    await pickOption(byId("watchlist-add-asset"), "ABCD3 — ABCD3");
    await typeIn("watchlist-add-notes", "Blocked");
    await byId("watchlist-add-submit").click();
    await expectAddError();
  });

  it("começar a editar um item apaga o erro do add", async () => {
    // Exige antes que o erro exista: sem isso, "sumiu" passa sobre um erro que nunca apareceu.
    await expectAddError();
    await byId(`watchlist-item-edit-${itemOne}`).click();
    await errorIsGone(ADD_ERROR, "o erro do add deveria sumir ao começar a editar um item");
    await byId("watchlist-edit-notes").waitForDisplayed({ timeout: 20_000 });
  });

  it("salvar um item que o banco recusa mostra o erro sob o item, e só nele", async () => {
    await typeIn("watchlist-edit-notes", "Blocked");
    await byId("watchlist-edit-save").click();
    await expectErrorUnder(itemOne, UPDATE_ERROR, UPDATE_BLOCKED);
  });

  it("o Cancel apaga o erro do Save", async () => {
    await expectErrorUnder(itemOne, UPDATE_ERROR, UPDATE_BLOCKED);
    await byId("watchlist-edit-cancel").click();
    await errorIsGone(UPDATE_ERROR, "o erro deveria sumir ao cancelar a edição");
    await byId(`watchlist-item-edit-${itemOne}`).waitForDisplayed({ timeout: 20_000 });
  });

  it("remover o outro item com o erro do Save na tela troca um erro pelo outro", async () => {
    await saveOneBlockedAndGetRefused();
    // O 1º clique só arma o Delete e já apaga o erro (sem isso, a limpeza podia morar só no ramo que confirma).
    await byId(`watchlist-item-delete-${itemTwo}`).click();
    await errorIsGone(UPDATE_ERROR, "o erro do Save deveria sumir ao armar o Delete do outro item");
    await byId(`watchlist-item-delete-${itemTwo}`).click();
    await expectErrorUnder(itemTwo, REMOVE_ERROR, REMOVE_BLOCKED);
    await byId(`watchlist-item-row-${itemTwo}`).waitForDisplayed({ timeout: 20_000 });
  });

  it("salvar com o erro do remover de outro item na tela deixa só o erro do Save", async () => {
    // O Delete dos outros itens continua clicável com o item 1 em edição: o erro do remover está na tela.
    await expectErrorUnder(itemTwo, REMOVE_ERROR, REMOVE_BLOCKED);
    await typeIn("watchlist-edit-notes", "Blocked");
    await byId("watchlist-edit-save").click();
    await expectErrorUnder(itemOne, UPDATE_ERROR, UPDATE_BLOCKED);
    await errorIsGone(REMOVE_ERROR, "o erro do remover deveria sumir ao salvar o item 1");
  });

  it("o Cancel apaga o erro do remover de outro item", async () => {
    // Item 1 continua em edição; o 2º clique no Delete do item 2 confirma de novo (ele ficou armado) e o gatilho recusa.
    await byId(`watchlist-item-delete-${itemTwo}`).click();
    await expectErrorUnder(itemTwo, REMOVE_ERROR, REMOVE_BLOCKED);
    await byId("watchlist-edit-cancel").click();
    await errorIsGone(REMOVE_ERROR, "o erro do remover deveria sumir ao cancelar a edição do item 1");
  });

  it("começar a editar um item apaga o erro do remover", async () => {
    await byId(`watchlist-item-delete-${itemTwo}`).click();
    await expectErrorUnder(itemTwo, REMOVE_ERROR, REMOVE_BLOCKED);
    await byId(`watchlist-item-edit-${itemOne}`).click();
    await errorIsGone(REMOVE_ERROR, "o erro do remover deveria sumir ao começar a editar");
    await byId("watchlist-edit-notes").waitForDisplayed({ timeout: 20_000 });
  });

  it("adicionar com o erro do Save na tela deixa só o erro do add", async () => {
    await typeIn("watchlist-edit-notes", "Blocked");
    await byId("watchlist-edit-save").click();
    await expectErrorUnder(itemOne, UPDATE_ERROR, UPDATE_BLOCKED);
    // O formulário de adicionar ainda tem o ativo e as notas 'Blocked' da tentativa anterior.
    await byId("watchlist-add-submit").click();
    await expectAddError();
    await errorIsGone(UPDATE_ERROR, "o erro do Save deveria sumir ao adicionar");
  });

  it("trocar de watchlist apaga o erro do add", async () => {
    await expectAddError();
    await pickOption(byId("watchlist-select"), "Lista 2");
    await errorIsGone(ADD_ERROR, "o erro do add deveria sumir ao trocar de watchlist");
  });

  it("criar uma watchlist com o erro do add da outra na tela não leva o erro para a lista nova", async () => {
    // O formulário ainda tem o ativo e as notas 'Blocked': o add falha na Lista 1. Criar a lista seleciona a nova por
    // código, sem passar pelo select, e o erro do add não pertence a ela.
    await pickOption(byId("watchlist-select"), "Lista 1");
    await byId("watchlist-add-submit").click();
    await expectAddError();
    await typeIn("watchlist-new-name", "Lista 3");
    await byId("watchlist-create-submit").click();
    await waitForText(byId("watchlist-select"), (text) => text.includes("Lista 3"), "a Lista 3 deveria ficar selecionada");
    await errorIsGone(ADD_ERROR, "o erro do add da Lista 1 não deveria aparecer na Lista 3");
  });

  it("salvar com sucesso depois de um erro do Save: o erro some e as notas novas aparecem", async () => {
    await pickOption(byId("watchlist-select"), "Lista 1");
    await byId(`watchlist-item-row-${itemOne}`).waitForDisplayed({ timeout: 20_000 });
    if (!(await byId("watchlist-edit-notes").isExisting())) await byId(`watchlist-item-edit-${itemOne}`).click();
    await typeIn("watchlist-edit-notes", "Blocked");
    await byId("watchlist-edit-save").click();
    await expectErrorUnder(itemOne, UPDATE_ERROR, UPDATE_BLOCKED);
    await typeIn("watchlist-edit-notes", "Ok");
    await byId("watchlist-edit-save").click();
    await errorIsGone(UPDATE_ERROR, "o erro deveria sumir depois de um Save com sucesso");
    await waitForText(byId(`watchlist-item-row-${itemOne}`), (text) => text.includes("Ok"), "as notas novas deveriam aparecer na linha do item 1");
  });
});
