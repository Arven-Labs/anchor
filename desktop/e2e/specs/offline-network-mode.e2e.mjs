import { browser } from "@wdio/globals";
import { byId, enterWorkspace, sql } from "./helpers.mjs";

// P36: o React Query pausa mutations e queries quando a janela diz "offline" (`networkMode` padrão `online`), mas o
// `invoke` do Tauri é IPC local e não usa a rede. Com o evento `offline`, a estrela ficava presa em `isPending` e nada
// gravava. O teste dispara os eventos `offline` e `online` à mão (o CI não tira a rede do runner): prova a reação do app AOS
// eventos, não que o webview os emite sozinho. A tela fica aberta entre os `it`, então depois da 1ª falha os seguintes caem em cascata: só a
// 1ª na ordem do log é atribuível.
let assetId;
let workspaceId;

const star = () => byId(`asset-star-${assetId}`);
const favoriteCount = () => Number(sql(`SELECT count(*) FROM asset_favorites WHERE asset_id = ${assetId}`));

async function expectStar(label, message) {
  await browser.waitUntil(async () => (await star().getAttribute("aria-label")) === label, { timeoutMsg: message });
}

async function expectFavoriteCount(expected, message) {
  await browser.waitUntil(async () => favoriteCount() === expected, { timeoutMsg: message });
}

describe("Anchor — as mutations e queries seguem rodando com o evento offline da janela, de ponta a ponta", () => {
  // Cada spec roda num app e num banco novos.
  it("semeia o ativo e abre a aba Assets com a estrela habilitada", async () => {
    await enterWorkspace("E2E Offline Mode");
    workspaceId = sql("SELECT id FROM workspace WHERE name = 'E2E Offline Mode'");
    sql(`INSERT INTO portfolio (workspace_id, name, created_at) VALUES (${workspaceId}, 'Main', '2026-01-01T00:00:00Z')`);
    sql(
      "INSERT INTO assets (ticker, name, asset_class, currency, exposure_type, exposure_value, created_at) " +
        "VALUES ('ABCD3', 'ABCD3', 'etf_br', 'BRL', 'pais', 'BR', '2026-01-01T00:00:00Z')",
    );
    assetId = sql("SELECT id FROM assets WHERE ticker = 'ABCD3'");
    await byId("nav-portfolio").click();
    await byId("portfolio-tab-assets").click();
    await expectStar("Add to favorites", "a estrela do ABCD3 deveria começar sem favorito");
    if (!(await star().isEnabled())) throw new Error("a estrela deveria começar habilitada");
  });

  it("com o evento offline, favoritar grava e a estrela destrava (a mutation não pausa)", async () => {
    await browser.execute(() => window.dispatchEvent(new Event("offline")));
    await star().click();
    await expectFavoriteCount(1, "o favorito deveria ser gravado mesmo com o evento offline");
    await browser.waitUntil(async () => await star().isEnabled(), {
      timeoutMsg: "a estrela deveria destravar depois de salvar (a mutation não pode ficar pausada)",
    });
  });

  it("ainda offline, a lista de favoritos é relida e a estrela mostra o novo estado (a query não pausa)", async () => {
    // Exige antes que a gravação tenha acontecido: sem isso o rótulo "novo" passaria sobre um save que nunca rodou.
    await expectFavoriteCount(1, "o favorito deveria estar gravado antes de olhar o rótulo");
    await expectStar("Remove from favorites", "a estrela deveria virar favorita (o refetch não pode ficar pausado)");
  });

  it("ainda offline, desfavoritar grava e o rótulo volta (nada ficou preso depois do 1º ciclo)", async () => {
    await expectStar("Remove from favorites", "a estrela deveria estar favorita antes de desfavoritar");
    await star().click();
    await expectFavoriteCount(0, "o favorito deveria ser removido mesmo offline");
    await expectStar("Add to favorites", "a estrela deveria voltar a 'Add to favorites'");
  });

  it("ao voltar online, as queries ativas e velhas são relidas (refetchOnReconnect)", async () => {
    // Depende do `offline` do 2º `it` (o `online` só dispara a releitura se o estado de rede mudou): isolado, falharia.
    // O favorito entra pelo banco, por fora do app: só uma releitura mostra a estrela nova. A premissa vem antes (o
    // rótulo ainda é o velho), para não passar sobre uma releitura que outro gatilho (foco) já tenha feito.
    await expectStar("Add to favorites", "a estrela deveria estar sem favorito antes de voltar online");
    sql(
      "INSERT INTO asset_favorites (workspace_id, asset_id, created_at) " +
        `VALUES (${workspaceId}, ${assetId}, '2026-01-01T00:00:00Z')`,
    );
    await browser.execute(() => window.dispatchEvent(new Event("online")));
    await expectStar("Remove from favorites", "ao voltar online a lista de favoritos deveria ser relida");
  });
});
