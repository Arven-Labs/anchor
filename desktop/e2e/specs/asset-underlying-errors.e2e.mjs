import { $, $$, browser } from "@wdio/globals";
import { byId, enterWorkspace, pickOption, sql, waitForText } from "./helpers.mjs";

// P35: o erro de trocar o Underlying de um BDR (select da coluna) aparece NA LINHA do ativo e some quando a pessoa segue
// em frente (outra estrela, outro select, "Add asset"). A tabela passa a ter dois erros de linha possíveis (o da
// estrela, do #502, e este), então cada ação apaga o do outro: um erro de linha por vez. A tela fica aberta entre os
// `it`, então depois da 1ª falha os seguintes caem em cascata: só a 1ª na ordem do log é atribuível.
//
// Pela tela o backend não recusa nada (as opções do select são as que ele aceita), então dois gatilhos SQLite fazem a
// escrita falhar de verdade.
const STAR_BLOCKED = "favorite add blocked by test";
const UNDERLYING_BLOCKED = "underlying blocked by test";
const STAR_ERROR = "asset-favorite-error";
const UNDERLYING_ERROR = "asset-underlying-error";

let assetEtf; // ABCD3: a estrela dele sempre falha (gatilho no insert do favorito)
let bdrBlocked; // BDRX34: trocar o Underlying para "International stock" é recusado
let bdrFree; // BDRY34: a estrela e o Underlying (outro valor) dão certo

// Qualquer erro de linha da tabela, de qualquer tipo: a regra é "um erro por vez", então a contagem é de tudo.
const ANY_ROW_ERROR = `[data-testid="${STAR_ERROR}"], [data-testid="${UNDERLYING_ERROR}"]`;

const row = (id) => `[data-testid="asset-row-${id}"]`;

// O erro mora numa linha logo abaixo do ativo: o seletor `+ tr` prova que está sob o ativo certo.
const errorUnder = (id, testid) => $(`${row(id)} + tr [data-testid="${testid}"]`);

async function allErrors() {
  return Array.from(await $$(ANY_ROW_ERROR));
}

async function expectNoErrors(message) {
  await browser.waitUntil(async () => (await allErrors()).length === 0, { timeoutMsg: message });
}

// Exige o erro com o texto, sob o ativo certo, e que seja o ÚNICO erro de linha da tela (de qualquer tipo).
async function expectOnlyErrorUnder(id, testid, fragment) {
  const element = errorUnder(id, testid);
  await element.waitForDisplayed({ timeout: 20_000 });
  await waitForText(element, (text) => text.includes(fragment), `o erro do ativo ${id} deveria dizer ${fragment}`);
  const all = await allErrors();
  if (all.length !== 1) throw new Error(`deveria haver 1 erro de linha na tela, e há ${all.length}`);
}

const underlying = (id) => byId(`asset-underlying-${id}`);

async function expectUnderlyingText(id, label) {
  await waitForText(underlying(id), (text) => text.includes(label), `o Underlying do ativo ${id} deveria mostrar ${label}`);
}

const starLabel = (id) => byId(`asset-star-${id}`).getAttribute("aria-label");

async function expectStar(id, label) {
  await browser.waitUntil(async () => (await starLabel(id)) === label, {
    timeoutMsg: `a estrela do ativo ${id} deveria dizer ${label}`,
  });
}

// Troca o Underlying do BDRX34 para "International stock": o gatilho recusa e o erro aparece sob ele.
async function refuseUnderlying() {
  await pickOption(underlying(bdrBlocked), "International stock");
  await expectOnlyErrorUnder(bdrBlocked, UNDERLYING_ERROR, UNDERLYING_BLOCKED);
}

describe("Anchor — erro do select de Underlying de um BDR na aba Assets, de ponta a ponta", () => {
  // Cada spec roda num app e num banco novos.
  it("semeia os ativos, instala os gatilhos e abre a aba Assets", async () => {
    await enterWorkspace("E2E Asset Underlying Errors");
    const workspace = sql("SELECT id FROM workspace WHERE name = 'E2E Asset Underlying Errors'");
    sql(`INSERT INTO portfolio (workspace_id, name, created_at) VALUES (${workspace}, 'Main', '2026-01-01T00:00:00Z')`);
    for (const [ticker, assetClass] of [
      ["ABCD3", "etf_br"],
      ["BDRX34", "bdr"],
      ["BDRY34", "bdr"],
    ]) {
      sql(
        "INSERT INTO assets (ticker, name, asset_class, currency, exposure_type, exposure_value, created_at) " +
          `VALUES ('${ticker}', '${ticker}', '${assetClass}', 'BRL', 'pais', 'BR', '2026-01-01T00:00:00Z')`,
      );
    }
    assetEtf = sql("SELECT id FROM assets WHERE ticker = 'ABCD3'");
    bdrBlocked = sql("SELECT id FROM assets WHERE ticker = 'BDRX34'");
    bdrFree = sql("SELECT id FROM assets WHERE ticker = 'BDRY34'");
    sql(
      `CREATE TRIGGER block_star_add BEFORE INSERT ON asset_favorites WHEN NEW.asset_id = ${assetEtf} ` +
        `BEGIN SELECT RAISE(ABORT, '${STAR_BLOCKED}'); END`,
    );
    sql(
      "CREATE TRIGGER block_underlying BEFORE UPDATE ON assets WHEN NEW.underlying_asset_class = 'acao_internacional' " +
        `BEGIN SELECT RAISE(ABORT, '${UNDERLYING_BLOCKED}'); END`,
    );
    await byId("nav-portfolio").click();
    await byId("portfolio-tab-assets").click();
    await expectUnderlyingText(bdrBlocked, "Not specified");
    await expectUnderlyingText(bdrFree, "Not specified");
  });

  it("trocar o Underlying para um valor que o banco recusa mostra o erro sob o ativo, e o select volta", async () => {
    await refuseUnderlying();
    await expectUnderlyingText(bdrBlocked, "Not specified");
  });

  it("recusar o Underlying de outro BDR passa o erro para ele, um erro só", async () => {
    // Exige antes que o erro do 1º exista: sem isso, "passou para o outro" passa sobre um erro que nunca apareceu.
    await expectOnlyErrorUnder(bdrBlocked, UNDERLYING_ERROR, UNDERLYING_BLOCKED);
    await pickOption(underlying(bdrFree), "International stock");
    await expectOnlyErrorUnder(bdrFree, UNDERLYING_ERROR, UNDERLYING_BLOCKED);
    if (await errorUnder(bdrBlocked, UNDERLYING_ERROR).isExisting()) throw new Error("o erro do 1º BDR deveria ter saído");
    await expectUnderlyingText(bdrFree, "Not specified");
  });

  it("trocar o Underlying com sucesso mostra o valor novo e deixa a tela sem erro", async () => {
    // Caracterização: o `mutate()` da própria mutation já troca o erro; o que vale aqui é o valor novo depois do refetch.
    await expectOnlyErrorUnder(bdrFree, UNDERLYING_ERROR, UNDERLYING_BLOCKED);
    await pickOption(underlying(bdrFree), "ETF (US)");
    await expectUnderlyingText(bdrFree, "ETF (US)");
    await expectNoErrors("o erro do Underlying deveria sumir quando a troca seguinte dá certo");
  });

  it("favoritar um ativo com sucesso apaga o erro do Underlying", async () => {
    await refuseUnderlying();
    await byId(`asset-star-${bdrFree}`).click();
    await expectStar(bdrFree, "Remove from favorites");
    await expectNoErrors("o erro do Underlying deveria sumir quando a estrela de outro ativo dá certo");
  });

  it("favoritar um ativo que o banco recusa apaga o erro do Underlying e mostra só o da estrela", async () => {
    await refuseUnderlying();
    await byId(`asset-star-${assetEtf}`).click();
    await expectOnlyErrorUnder(assetEtf, STAR_ERROR, STAR_BLOCKED);
  });

  it("trocar o Underlying para um valor recusado apaga o erro da estrela e mostra só o do Underlying", async () => {
    await expectOnlyErrorUnder(assetEtf, STAR_ERROR, STAR_BLOCKED);
    await refuseUnderlying();
  });

  it("abrir o diálogo Add asset apaga o erro do Underlying", async () => {
    await expectOnlyErrorUnder(bdrBlocked, UNDERLYING_ERROR, UNDERLYING_BLOCKED);
    await byId("asset-add-open").click();
    await expectNoErrors("o erro do Underlying deveria sumir ao abrir o Add asset");
    // O diálogo precisa estar aberto antes do Escape (senão o Escape sai antes do listener e "fechou" passa sem ter aberto).
    await $('[role="dialog"]').waitForDisplayed({ timeout: 10_000, timeoutMsg: "o diálogo Add asset deveria abrir" });
    await browser.keys("Escape");
    await $('[role="dialog"]').waitForDisplayed({ reverse: true, timeout: 10_000, timeoutMsg: "o diálogo deveria fechar" });
  });
});
