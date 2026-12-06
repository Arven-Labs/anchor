import { $, $$, browser } from "@wdio/globals";
import { byId, enterWorkspace, pickOption, sql, waitForText } from "./helpers.mjs";

// P31, estrela da aba Assets: o erro de favoritar (insert) ou desfavoritar (delete) um ativo aparece NA LINHA dele e
// some quando a pessoa segue em frente (outra estrela, trocar o Underlying, abrir "Add asset"). A tela fica aberta
// entre os `it`, então depois da 1ª falha os seguintes caem em cascata: só a 1ª na ordem do log é atribuível.
//
// O backend não valida nada e o erro só vem do banco, então dois gatilhos SQLite fazem a escrita falhar de verdade.
const ADD_BLOCKED = "favorite add blocked by test";
const REMOVE_BLOCKED = "favorite remove blocked by test";
const ERROR = "asset-favorite-error";

let assetAdd; // ABCD3: não é favorito, e o gatilho recusa o insert
let assetRemove; // EFGH3: é favorito, e o gatilho recusa o delete
let assetBdr; // BDRX34: sem gatilho (a estrela dá certo) e com o select de Underlying

const row = (id) => `[data-testid="asset-row-${id}"]`;

// O erro mora numa linha logo abaixo do ativo: o seletor `+ tr` prova que está sob o ativo certo.
const errorUnder = (id) => $(`${row(id)} + tr [data-testid="${ERROR}"]`);

async function errors() {
  return Array.from(await $$(`[data-testid="${ERROR}"]`));
}

async function errorIsGone(message) {
  await browser.waitUntil(async () => (await errors()).length === 0, { timeoutMsg: message });
}

// Exige o erro com o texto, sob o ativo certo, e que seja o ÚNICO na tela.
async function expectOnlyErrorUnder(id, fragment) {
  const element = errorUnder(id);
  await element.waitForDisplayed({ timeout: 20_000 });
  await waitForText(element, (text) => text.includes(fragment), `o erro do ativo ${id} deveria dizer ${fragment}`);
  const all = await errors();
  if (all.length !== 1) throw new Error(`deveria haver 1 ${ERROR} na tela, e há ${all.length}`);
}

const starLabel = (id) => byId(`asset-star-${id}`).getAttribute("aria-label");

async function expectStar(id, label) {
  await browser.waitUntil(async () => (await starLabel(id)) === label, {
    timeoutMsg: `a estrela do ativo ${id} deveria dizer ${label}`,
  });
}

// Favoritar ABCD3: o gatilho recusa o insert e o erro aparece sob ele.
async function addAssetAndGetRefused() {
  await byId(`asset-star-${assetAdd}`).click();
  await expectOnlyErrorUnder(assetAdd, ADD_BLOCKED);
}

describe("Anchor — erro da estrela de favorito na aba Assets, de ponta a ponta", () => {
  // Cada spec roda num app e num banco novos.
  it("semeia os ativos e os favoritos, instala os gatilhos e abre a aba Assets", async () => {
    await enterWorkspace("E2E Asset Star Errors");
    const workspace = sql("SELECT id FROM workspace WHERE name = 'E2E Asset Star Errors'");
    sql(`INSERT INTO portfolio (workspace_id, name, created_at) VALUES (${workspace}, 'Main', '2026-01-01T00:00:00Z')`);
    for (const [ticker, assetClass] of [
      ["ABCD3", "etf_br"],
      ["EFGH3", "etf_br"],
      ["BDRX34", "bdr"],
    ]) {
      sql(
        "INSERT INTO assets (ticker, name, asset_class, currency, exposure_type, exposure_value, created_at) " +
          `VALUES ('${ticker}', '${ticker}', '${assetClass}', 'BRL', 'pais', 'BR', '2026-01-01T00:00:00Z')`,
      );
    }
    assetAdd = sql("SELECT id FROM assets WHERE ticker = 'ABCD3'");
    assetRemove = sql("SELECT id FROM assets WHERE ticker = 'EFGH3'");
    assetBdr = sql("SELECT id FROM assets WHERE ticker = 'BDRX34'");
    sql(
      "INSERT INTO asset_favorites (workspace_id, asset_id, created_at) " +
        `VALUES (${workspace}, ${assetRemove}, '2026-01-01T00:00:00Z')`,
    );
    sql(
      `CREATE TRIGGER block_favorite_add BEFORE INSERT ON asset_favorites WHEN NEW.asset_id = ${assetAdd} ` +
        `BEGIN SELECT RAISE(ABORT, '${ADD_BLOCKED}'); END`,
    );
    sql(
      `CREATE TRIGGER block_favorite_remove BEFORE DELETE ON asset_favorites WHEN OLD.asset_id = ${assetRemove} ` +
        `BEGIN SELECT RAISE(ABORT, '${REMOVE_BLOCKED}'); END`,
    );
    await byId("nav-portfolio").click();
    await byId("portfolio-tab-assets").click();
    await expectStar(assetAdd, "Add to favorites");
    await expectStar(assetRemove, "Remove from favorites");
    await expectStar(assetBdr, "Add to favorites");
  });

  it("favoritar um ativo que o banco recusa mostra o erro sob ele, e a estrela não muda", async () => {
    await addAssetAndGetRefused();
    await expectStar(assetAdd, "Add to favorites");
  });

  it("desfavoritar outro ativo que o banco recusa passa o erro para ele, um erro só", async () => {
    // Exige antes que o erro do 1º ativo exista: sem isso, "passou para o outro" passa sobre um erro que nunca apareceu.
    await expectOnlyErrorUnder(assetAdd, ADD_BLOCKED);
    await byId(`asset-star-${assetRemove}`).click();
    await expectOnlyErrorUnder(assetRemove, REMOVE_BLOCKED);
    if (await errorUnder(assetAdd).isExisting()) throw new Error("o erro do 1º ativo deveria ter saído");
    await expectStar(assetRemove, "Remove from favorites");
  });

  it("trocar o Underlying de um BDR apaga o erro da estrela", async () => {
    await expectOnlyErrorUnder(assetRemove, REMOVE_BLOCKED);
    await pickOption(byId(`asset-underlying-${assetBdr}`), "International stock");
    await errorIsGone("o erro da estrela deveria sumir ao trocar o Underlying");
  });

  it("abrir o diálogo Add asset apaga o erro da estrela", async () => {
    await addAssetAndGetRefused();
    await byId("asset-add-open").click();
    await errorIsGone("o erro da estrela deveria sumir ao abrir o Add asset");
    // O diálogo precisa estar aberto antes do Escape (senão o Escape sai antes do listener e "fechou" passa sem ter aberto).
    await $('[role="dialog"]').waitForDisplayed({ timeout: 10_000, timeoutMsg: "o diálogo Add asset deveria abrir" });
    await browser.keys("Escape");
    // O diálogo precisa fechar antes do próximo clique na tabela, senão ele intercepta.
    await $('[role="dialog"]').waitForDisplayed({ reverse: true, timeout: 10_000, timeoutMsg: "o diálogo deveria fechar" });
  });

  it("favoritar um ativo livre depois de um erro: o erro some e a estrela acende", async () => {
    await addAssetAndGetRefused();
    await byId(`asset-star-${assetBdr}`).click();
    await expectStar(assetBdr, "Remove from favorites");
    await errorIsGone("o erro da estrela deveria sumir quando outra estrela dá certo");
  });
});
