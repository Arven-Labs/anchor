import { $, $$, browser } from "@wdio/globals";
import { byId, enterWorkspace, pickOption, sql, waitForText } from "./helpers.mjs";

// P31 (b), parte Watchlist 2/2: o erro de remover um favorito, criar e apagar uma watchlist aparece (o do favorito NA
// LINHA dele, os outros dois junto do controle) e some quando a pessoa segue em frente, um erro por vez em toda a
// tela. A tela fica aberta entre os `it`, então depois da 1ª falha os seguintes caem em cascata: só a 1ª na ordem do
// log é atribuível.
//
// O backend não valida nada e o erro só vem do banco, então três gatilhos SQLite fazem a escrita falhar de verdade.
const FAVORITE_BLOCKED = "favorite blocked by test";
const CREATE_BLOCKED = "create blocked by test";
const DELETE_BLOCKED = "delete blocked by test";
const FAVORITE_ERROR = "watchlist-favorite-error";
const CREATE_ERROR = "watchlist-create-error";
const DELETE_ERROR = "watchlist-delete-error";

let assetFree; // ABCD3: o favorito que o banco deixa remover
let assetLocked; // EFGH3: o favorito que o gatilho impede de remover

// Qualquer erro de qualquer área da tela: a regra é "um erro por vez", então a contagem é de tudo.
const ANY_ERROR = '[data-testid^="watchlist-"][data-testid$="-error"]';

const favoriteRowId = (assetId) => `watchlist-favorite-row-${assetId}`;
const favoriteRow = (assetId) => `[data-testid="${favoriteRowId(assetId)}"]`;

// O erro do favorito mora numa linha logo abaixo dele: o seletor `+ tr` prova que está sob o favorito certo.
const favoriteErrorUnder = (assetId) => $(`${favoriteRow(assetId)} + tr [data-testid="${FAVORITE_ERROR}"]`);

async function allErrors() {
  return Array.from(await $$(ANY_ERROR));
}

async function expectNoErrors(message) {
  await browser.waitUntil(async () => (await allErrors()).length === 0, { timeoutMsg: message });
}

// Exige o erro com o texto e que ele seja o ÚNICO erro da tela (de qualquer área).
async function expectOnlyError(element, fragment, who) {
  await element.waitForDisplayed({ timeout: 20_000 });
  await waitForText(element, (text) => text.includes(fragment), `o erro de ${who} deveria dizer ${fragment}`);
  const all = await allErrors();
  if (all.length !== 1) throw new Error(`deveria haver 1 erro na tela, e há ${all.length}`);
}

const expectFavoriteError = (assetId) =>
  expectOnlyError(favoriteErrorUnder(assetId), FAVORITE_BLOCKED, `o favorito ${assetId}`);
const expectCreateError = () => expectOnlyError(byId(CREATE_ERROR), CREATE_BLOCKED, "criar");
const expectDeleteError = () => expectOnlyError(byId(DELETE_ERROR), DELETE_BLOCKED, "apagar");

async function typeIn(testid, value) {
  await byId(testid).setValue(value);
  await browser.waitUntil(async () => (await byId(testid).getValue()) === value, {
    timeoutMsg: `o campo ${testid} deveria ficar com ${value}`,
  });
}

async function createWatchlist(name) {
  await typeIn("watchlist-new-name", name);
  await byId("watchlist-create-submit").click();
}

async function expectDeleteButton(label) {
  await waitForText(byId("watchlist-delete"), (text) => text.trim() === label, `o botão de apagar deveria dizer ${label}`);
}

async function expectSelected(name) {
  await waitForText(byId("watchlist-select"), (text) => text.includes(name), `a watchlist selecionada deveria ser ${name}`);
}

// Tenta remover o favorito EFGH3 e o banco recusa: o erro aparece sob ele.
async function removeLockedFavoriteAndGetRefused() {
  await byId(`watchlist-favorite-remove-${assetLocked}`).click();
  await expectFavoriteError(assetLocked);
}

describe("Anchor — erros de remover favorito, criar e apagar watchlist, de ponta a ponta", () => {
  // Cada spec roda num app e num banco novos.
  it("semeia os ativos, os favoritos e as watchlists, instala os gatilhos e abre a aba", async () => {
    await enterWorkspace("E2E Watchlist Errors 2");
    const workspace = sql("SELECT id FROM workspace WHERE name = 'E2E Watchlist Errors 2'");
    sql(`INSERT INTO portfolio (workspace_id, name, created_at) VALUES (${workspace}, 'Main', '2026-01-01T00:00:00Z')`);
    for (const ticker of ["ABCD3", "EFGH3"]) {
      sql(
        "INSERT INTO assets (ticker, name, asset_class, currency, exposure_type, exposure_value, created_at) " +
          `VALUES ('${ticker}', '${ticker}', 'etf_br', 'BRL', 'pais', 'BR', '2026-01-01T00:00:00Z')`,
      );
    }
    assetFree = sql("SELECT id FROM assets WHERE ticker = 'ABCD3'");
    assetLocked = sql("SELECT id FROM assets WHERE ticker = 'EFGH3'");
    for (const asset of [assetFree, assetLocked]) {
      sql(
        "INSERT INTO asset_favorites (workspace_id, asset_id, created_at) " +
          `VALUES (${workspace}, ${asset}, '2026-01-01T00:00:00Z')`,
      );
    }
    for (const name of ["Lista 1", "Locked"]) {
      sql(`INSERT INTO watchlists (workspace_id, name, created_at) VALUES (${workspace}, '${name}', '2026-01-01T00:00:00Z')`);
    }
    sql(
      `CREATE TRIGGER block_favorite_remove BEFORE DELETE ON asset_favorites WHEN OLD.asset_id = ${assetLocked} ` +
        `BEGIN SELECT RAISE(ABORT, '${FAVORITE_BLOCKED}'); END`,
    );
    sql(
      "CREATE TRIGGER block_watchlist_create BEFORE INSERT ON watchlists WHEN NEW.name = 'Blocked' " +
        `BEGIN SELECT RAISE(ABORT, '${CREATE_BLOCKED}'); END`,
    );
    sql(
      "CREATE TRIGGER block_watchlist_delete BEFORE DELETE ON watchlists WHEN OLD.name = 'Locked' " +
        `BEGIN SELECT RAISE(ABORT, '${DELETE_BLOCKED}'); END`,
    );
    await byId("nav-portfolio").click();
    await byId("portfolio-tab-watchlists").click();
    await byId(`watchlist-favorite-remove-${assetLocked}`).waitForDisplayed({ timeout: 20_000 });
    await byId(`watchlist-favorite-remove-${assetFree}`).waitForDisplayed({ timeout: 20_000 });
  });

  it("remover um favorito que o banco recusa mostra o erro sob ele, e só nele", async () => {
    await removeLockedFavoriteAndGetRefused();
    // O outro favorito continua sem erro sob ele.
    if (await favoriteErrorUnder(assetFree).isExisting()) throw new Error("o favorito livre não deveria ter erro sob ele");
  });

  it("criar uma watchlist que o banco recusa apaga o erro do favorito e mostra só o de criar", async () => {
    await expectFavoriteError(assetLocked);
    await createWatchlist("Blocked");
    await expectCreateError();
  });

  it("escolher outra watchlist apaga o erro de criar", async () => {
    await expectCreateError();
    await pickOption(byId("watchlist-select"), "Locked");
    await expectNoErrors("o erro de criar deveria sumir ao escolher uma watchlist");
    await expectSelected("Locked");
  });

  it("armar o Delete apaga o erro do favorito e não mostra erro nenhum ainda", async () => {
    await removeLockedFavoriteAndGetRefused();
    await byId("watchlist-delete").click();
    await expectNoErrors("o erro do favorito deveria sumir ao armar o Delete da watchlist");
    await expectDeleteButton("Confirm?");
  });

  it("confirmar o Delete que o banco recusa mostra o erro de apagar, e só ele", async () => {
    await byId("watchlist-delete").click();
    await expectDeleteError();
  });

  it("trocar de watchlist apaga o erro de apagar, e ele não volta ao voltar para a mesma", async () => {
    await expectDeleteError();
    await pickOption(byId("watchlist-select"), "Lista 1");
    await expectNoErrors("o erro de apagar deveria sumir ao trocar de watchlist");
    await expectDeleteButton("Delete");
    await pickOption(byId("watchlist-select"), "Locked");
    await expectSelected("Locked");
    await expectNoErrors("o erro de apagar não deveria voltar ao selecionar a watchlist de novo");
    await expectDeleteButton("Delete");
  });

  it("criar uma watchlist que o banco recusa apaga o erro de apagar e mostra só o de criar", async () => {
    await byId("watchlist-delete").click();
    await byId("watchlist-delete").click();
    await expectDeleteError();
    await createWatchlist("Blocked");
    await expectCreateError();
  });

  it("remover um favorito recusado apaga o erro de criar e mostra só o do favorito", async () => {
    await expectCreateError();
    await removeLockedFavoriteAndGetRefused();
  });

  it("remover o outro favorito com sucesso apaga o erro e tira a linha da tabela", async () => {
    await expectFavoriteError(assetLocked);
    await byId(`watchlist-favorite-remove-${assetFree}`).click();
    await byId(favoriteRowId(assetFree)).waitForDisplayed({
      reverse: true,
      timeout: 20_000,
      timeoutMsg: "o favorito livre deveria sair da tabela",
    });
    await expectNoErrors("o erro do favorito deveria sumir depois de remover o outro favorito");
  });

  it("criar uma watchlist com sucesso depois de um erro de criar apaga o erro e seleciona a nova", async () => {
    await createWatchlist("Blocked");
    await expectCreateError();
    await createWatchlist("Lista 3");
    await expectNoErrors("o erro de criar deveria sumir quando a criação seguinte dá certo");
    await expectSelected("Lista 3");
    // Só depois de a criação terminar: o clear síncrono do clique já apagou o erro antes disso.
    await expectNoErrors("a criação que deu certo não deveria deixar erro na tela");
  });

  it("criar uma watchlist desarma o Delete: a lista nova não nasce com o Confirm? armado", async () => {
    // O Delete de "Locked" ficou armado desde o `it` 8 (a falha de apagar não desarma); criar "Lista 3" trocou a seleção.
    await expectDeleteButton("Delete");
  });
});
