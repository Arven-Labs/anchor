import { $, browser } from "@wdio/globals";
import { byId, enterWorkspace, sql, waitForText } from "./helpers.mjs";

// P37 (h): (1) o erro de um limite mensal recusado some quando a pessoa corrige o campo, no criar e no editar;
// (2) na edição, um texto que o navegador não aceita como número (`1e400`, medido no #810: o campo vira "" com
// `badInput`) não pode apagar o limite que já existia: o Salvar fica desabilitado. O diálogo fica aberto entre os
// `it`, então depois da 1ª falha os seguintes caem em cascata: só a 1ª na ordem do log é atribuível.

const CREATE_ERROR = "category-create-error";
const UPDATE_ERROR = "category-update-error";
const REFUSED = "greater than zero";

const createLimit = () => $('form input[type="number"]');
const editLimit = () => $('tr input[type="number"]');
const limitOfLazer = () => sql("SELECT limite_mensal FROM general_transaction_categories WHERE nome = 'Lazer'");

async function errorIsGone(testid, message) {
  await browser.waitUntil(async () => !(await byId(testid).isExisting()), { timeoutMsg: message });
}

// Apaga por teclado e digita: o `setValue` do WebDriver limpa o campo SEM disparar `input`, o estado do React
// continua com o valor antigo, e o re-render do bloqueio reescreve o campo (medido: "-5" virava "105").
async function retype(field, value) {
  await field.click();
  await browser.keys(["Control", "a"]);
  await browser.keys("Backspace");
  await field.addValue(value);
}

async function typeLimit(field, value) {
  await retype(field, value);
  // O campo é controlado pelo React: confere o que ficou digitado antes de seguir.
  let seen;
  try {
    await browser.waitUntil(async () => (seen = await field.getValue()) === value, { timeout: 5000 });
  } catch {
    const state = await browser.execute((el) => [el.value, el.validity.badInput], field);
    throw new Error(
      `o campo de limite deveria ficar com ${value}; getValue=${JSON.stringify(seen)} value/badInput=${JSON.stringify(state)}`,
    );
  }
}

describe("Anchor — limite mensal de categoria, de ponta a ponta", () => {
  it("semeia Lazer com limite 10 e abre o gerenciador", async () => {
    await enterWorkspace("E2E Category Limit");
    const workspace = sql("SELECT id FROM workspace WHERE name = 'E2E Category Limit'");
    sql(
      "INSERT INTO general_transaction_categories (workspace_id, nome, limite_mensal, created_at) " +
        `VALUES (${workspace}, 'Lazer', 10, '2026-01-01T00:00:00Z')`,
    );
    await byId("nav-finances").click();
    await byId("finances-tab-transactions").click();
    await byId("category-manage").click();
    await byId("category-row-edit-Lazer").waitForDisplayed({ timeout: 20_000 });
  });

  it("o erro do criar com limite recusado some ao corrigir o limite", async () => {
    await byId("category-name").setValue("Nova");
    await typeLimit(await createLimit(), "-5");
    await byId("category-add").click();
    await byId(CREATE_ERROR).waitForDisplayed({ timeout: 20_000 });
    await waitForText(
      byId(CREATE_ERROR),
      (text) => text.includes(REFUSED),
      "o erro do limite recusado deveria aparecer ao criar com limite -5",
    );
    await typeLimit(await createLimit(), "10");
    await errorIsGone(CREATE_ERROR, "o erro do criar deveria sumir ao corrigir o limite");
  });

  it("o erro do editar com limite recusado some ao corrigir o limite da edição", async () => {
    await byId("category-row-edit-Lazer").click();
    await typeLimit(await editLimit(), "-5");
    await byId("category-edit-save").click();
    await byId(UPDATE_ERROR).waitForDisplayed({ timeout: 20_000 });
    await waitForText(
      byId(UPDATE_ERROR),
      (text) => text.includes(REFUSED),
      "o erro do limite recusado deveria aparecer ao editar Lazer com limite -5",
    );
    await typeLimit(await editLimit(), "20");
    await errorIsGone(UPDATE_ERROR, "o erro do editar deveria sumir ao corrigir o limite");
  });

  it("limite que o navegador não aceita como número desabilita o Salvar e não apaga o limite", async () => {
    // Premissa: Lazer continua com 10 (as recusas acima não gravaram nada) e o Salvar está habilitado.
    await browser.waitUntil(async () => limitOfLazer() === "10.0", { timeoutMsg: "Lazer deveria continuar com 10" });
    await typeLimit(await editLimit(), "20");
    await browser.waitUntil(async () => await byId("category-edit-save").isEnabled(), {
      timeoutMsg: "o Salvar deveria estar habilitado com um limite válido",
    });
    // `1e400` vira "" com `badInput` no WebKitGTK (medido no #810); o campo fica vazio para o `getValue`.
    await retype(await editLimit(), "1e400");
    await browser.waitUntil(async () => !(await byId("category-edit-save").isEnabled()), {
      timeoutMsg: "o Salvar deveria ficar desabilitado com um texto que não é número",
    });
    // Clique por JS: o do WebDriver num botão desabilitado pode lançar "not interactable", e o que se quer provar é
    // que o clique não grava nada (o `click()` do DOM num `disabled` não dispara o `onClick`).
    await browser.execute((el) => el.click(), await byId("category-edit-save"));
    await browser.pause(2000);
    if (limitOfLazer() !== "10.0") throw new Error(`o limite de Lazer deveria continuar 10.0, está ${limitOfLazer()}`);
  });

  it("corrigir o texto reabilita o Salvar e grava o limite novo", async () => {
    await typeLimit(await editLimit(), "30");
    await browser.waitUntil(async () => await byId("category-edit-save").isEnabled(), {
      timeoutMsg: "o Salvar deveria voltar a habilitar com um limite válido",
    });
    await byId("category-edit-save").click();
    await browser.waitUntil(async () => limitOfLazer() === "30.0", { timeoutMsg: "Lazer deveria ficar com 30" });
  });

  it("cancelar a edição inválida e editar de novo começa com o Salvar habilitado", async () => {
    await byId("category-row-edit-Lazer").click();
    await retype(await editLimit(), "1e400");
    await browser.waitUntil(async () => !(await byId("category-edit-save").isEnabled()), {
      timeoutMsg: "premissa: o Salvar deveria ficar desabilitado com um texto que não é número",
    });
    await byId("category-edit-cancel").click();
    await byId("category-row-edit-Lazer").waitForDisplayed({ timeout: 20_000 });
    await byId("category-row-edit-Lazer").click();
    await browser.waitUntil(async () => await byId("category-edit-save").isEnabled(), {
      timeoutMsg: "uma edição nova não pode herdar o bloqueio da anterior",
    });
  });

  it("fechar o diálogo com Escape no meio de uma edição inválida e reabrir começa com o Salvar habilitado", async () => {
    await retype(await editLimit(), "1e400");
    await browser.waitUntil(async () => !(await byId("category-edit-save").isEnabled()), {
      timeoutMsg: "premissa: o Salvar deveria ficar desabilitado com um texto que não é número",
    });
    await browser.keys("Escape");
    await browser.waitUntil(async () => !(await byId("category-name").isDisplayed()), {
      timeoutMsg: "o diálogo deveria fechar com Escape",
    });
    await byId("category-manage").click();
    await byId("category-row-edit-Lazer").waitForDisplayed({ timeout: 20_000 });
    await byId("category-row-edit-Lazer").click();
    await browser.waitUntil(async () => await byId("category-edit-save").isEnabled(), {
      timeoutMsg: "uma edição aberta depois de fechar o diálogo não pode herdar o bloqueio",
    });
  });

  it("limpar o campo de propósito continua removendo o limite (grava NULL)", async () => {
    // Premissa: Lazer está com 30 (teste 5) e a edição está aberta.
    await browser.waitUntil(async () => limitOfLazer() === "30.0", { timeoutMsg: "premissa: Lazer deveria ter 30" });
    await (await editLimit()).click();
    await browser.keys(["Control", "a"]);
    await browser.keys("Backspace");
    await browser.waitUntil(async () => (await (await editLimit()).getValue()) === "", {
      timeoutMsg: "o campo de limite deveria ficar vazio",
    });
    await browser.waitUntil(async () => await byId("category-edit-save").isEnabled(), {
      timeoutMsg: "o Salvar deveria ficar habilitado com o campo vazio (sem limite)",
    });
    await byId("category-edit-save").click();
    await browser.waitUntil(async () => limitOfLazer() === "", { timeoutMsg: "Lazer deveria ficar sem limite (NULL)" });
  });

  it("texto inválido num campo que estava vazio também bloqueia o Salvar, e apagá-lo libera", async () => {
    // Premissa: Lazer está sem limite (teste anterior). O navegador mantém `value` "" ao digitar `e`, então o
    // `onChange` do React não dispara; só o evento `input` mostra o `badInput`.
    await byId("category-row-edit-Lazer").click();
    await (await editLimit()).click();
    if ((await (await editLimit()).getValue()) !== "") throw new Error("premissa: o campo deveria abrir vazio");
    await browser.waitUntil(async () => await byId("category-edit-save").isEnabled(), {
      timeoutMsg: "premissa: o Salvar deveria abrir habilitado antes de digitar o texto inválido",
    });
    await browser.keys("e");
    await browser.waitUntil(async () => !(await byId("category-edit-save").isEnabled()), {
      timeoutMsg: "o Salvar deveria ficar desabilitado com `e` num campo que estava vazio",
    });
    await browser.keys("Backspace");
    await browser.waitUntil(async () => await byId("category-edit-save").isEnabled(), {
      timeoutMsg: "o Salvar deveria voltar a habilitar ao apagar o texto inválido",
    });
  });
});
