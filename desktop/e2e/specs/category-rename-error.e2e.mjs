import { $$, browser } from "@wdio/globals";
import { byId, enterWorkspace, waitForText } from "./helpers.mjs";

// P28: o erro de renomear uma categoria para um nome que outra já usa (P24) tem de sumir quando a pessoa
// cancela a edição ou começa a editar outra linha. O diálogo fica aberto entre os `it`, então depois da
// 1ª falha os seguintes caem em cascata: só a 1ª na ordem do log é atribuível.

// `$$` devolve um objeto que não é iterável; `Array.from` dá a lista de verdade.
async function elementsOf(selector) {
  return Array.from(await $$(selector));
}

const UPDATE_ERROR = '[data-testid="category-update-error"]';

// Edita "Lazer" para o nome de "Mercado" e salva: o renomear é recusado e o erro aparece, conferido pelo
// texto (um erro que nunca apareceu deixaria o "sumiu" dos testes abaixo verde sem provar nada).
async function renameLazerToMercadoAndGetRefused() {
  await byId("category-row-edit-Lazer").click();
  await byId("category-edit-name").setValue("Mercado");
  // O campo é controlado pelo React e já vinha com "Lazer": confere o que ficou digitado antes de salvar.
  await browser.waitUntil(async () => (await byId("category-edit-name").getValue()) === "Mercado", {
    timeoutMsg: "o campo de edição deveria ficar com o nome Mercado",
  });
  await byId("category-edit-save").click();
  await byId("category-update-error").waitForDisplayed({ timeout: 20_000 });
  await waitForText(
    byId("category-update-error"),
    (text) => text.includes("already exists"),
    "o erro de nome repetido deveria aparecer ao renomear Lazer para Mercado",
  );
}

async function errorIsGone(message) {
  await browser.waitUntil(async () => (await elementsOf(UPDATE_ERROR)).length === 0, { timeoutMsg: message });
}

describe("Anchor — erro do renomear de categoria, de ponta a ponta", () => {
  // Cada spec roda num app e num banco novos: o diálogo aberto no fim não precisa ser fechado.
  it("cria duas categorias (Mercado e Lazer)", async () => {
    await enterWorkspace("E2E Categories");
    await byId("nav-finances").click();
    await byId("finances-tab-transactions").click();
    await byId("category-manage").click();
    for (const nome of ["Mercado", "Lazer"]) {
      await byId("category-name").setValue(nome);
      await byId("category-add").click();
      await byId(`category-row-edit-${nome}`).waitForDisplayed({ timeout: 20_000 });
    }
  });

  it("renomear Lazer para o nome de Mercado é recusado e Lazer continua na lista", async () => {
    await renameLazerToMercadoAndGetRefused();
    await byId("category-edit-cancel").click();
    await byId("category-row-edit-Lazer").waitForDisplayed({ timeout: 20_000 });
  });

  it("o erro some ao cancelar a edição", async () => {
    await renameLazerToMercadoAndGetRefused();
    await byId("category-edit-cancel").click();
    await errorIsGone("o erro do renomear deveria sumir ao cancelar a edição");
  });

  it("o erro some ao começar a editar outra categoria", async () => {
    await renameLazerToMercadoAndGetRefused();
    // Sem cancelar: o Edit de Mercado (a outra linha) continua clicável.
    await byId("category-row-edit-Mercado").click();
    await errorIsGone("o erro do renomear deveria sumir ao começar a editar outra categoria");
  });
});
