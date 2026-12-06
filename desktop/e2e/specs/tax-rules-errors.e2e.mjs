import { browser } from "@wdio/globals";
import { byId, clickCentered, enterWorkspace, sql, waitForText } from "./helpers.mjs";

// P31 (b), parte Tax: o erro de salvar ou resetar uma regra fiscal some quando a pessoa cancela, aperta Escape,
// começa a editar outra regra, clica Reset ou salva com sucesso, e o erro exibido é o da última ação. A tela fica
// aberta entre os `it`, então depois da 1ª falha os seguintes caem em cascata: só a 1ª na ordem do log é atribuível.
//
// A regra A (`common_rate`) nasce `user_edited = 1` para o botão Reset aparecer; a regra B é só a que se salva. Dois
// gatilhos SQLite fazem a escrita falhar de verdade (nada na tela provoca erro de banco):
//   - toda escrita que deixa `user_edited = 1` (um Save com valor diferente do oficial) → SAVE_BLOCKED;
//   - toda escrita que deixa `user_edited = 0` (um Reset) → RESET_BLOCKED.
const SAVE_BLOCKED = "save blocked by test";
const RESET_BLOCKED = "reset blocked by test";
const ERROR = "tax-rules-error";

let ruleA;
let ruleB;

async function errorIsGone(message) {
  await browser.waitUntil(async () => !(await byId(ERROR).isExisting()), { timeoutMsg: message });
}

// Edita B para 20 e salva: o gatilho recusa e o erro do Save aparece, conferido pelo texto (um erro que nunca
// apareceu deixaria o "sumiu" dos testes abaixo verde sem provar nada). B continua em edição.
async function saveBAndGetRefused() {
  await clickCentered(byId(`tax-edit-${ruleB}`));
  await byId(`tax-input-${ruleB}`).setValue("20");
  await byId(`tax-save-${ruleB}`).click();
  await waitForText(
    byId(ERROR),
    (text) => text.includes(SAVE_BLOCKED),
    "o erro do Save deveria aparecer ao salvar a regra B",
  );
}

describe("Anchor — erros de salvar e resetar regra fiscal, de ponta a ponta", () => {
  // Cada spec roda num app e num banco novos.
  it("semeia a regra A editada, instala os gatilhos que recusam Save e Reset e abre Settings → Taxes", async () => {
    await enterWorkspace("E2E Tax Errors");
    ruleA = sql(
      "SELECT id FROM tax_rules WHERE rule_key = 'common_rate' AND effective_from <= date('now') " +
        "ORDER BY effective_from DESC LIMIT 1",
    );
    // B: qualquer outra regra cujo valor oficial não seja o "20" que o teste digita (nem 0,2 de uma alíquota de 20%).
    ruleB = sql(
      `SELECT id FROM tax_rules WHERE id != ${ruleA} AND default_value NOT IN (20, 0.2) ORDER BY id LIMIT 1`,
    );
    // A semente vem ANTES dos gatilhos: o UPDATE abaixo não pode ser recusado.
    sql(`UPDATE tax_rules SET user_edited = 1 WHERE id = ${ruleA}`);
    sql(
      "CREATE TRIGGER block_tax_save BEFORE UPDATE ON tax_rules WHEN NEW.user_edited = 1 " +
        `BEGIN SELECT RAISE(ABORT, '${SAVE_BLOCKED}'); END`,
    );
    sql(
      "CREATE TRIGGER block_tax_reset BEFORE UPDATE ON tax_rules WHEN NEW.user_edited = 0 " +
        `BEGIN SELECT RAISE(ABORT, '${RESET_BLOCKED}'); END`,
    );
    await byId("open-settings").click();
    await byId("settings-section-Taxes").click();
    await byId(`tax-reset-${ruleA}`).waitForDisplayed({ timeout: 20_000 });
  });

  it("salvar uma regra que o banco recusa mostra o erro do Save", async () => {
    await saveBAndGetRefused();
  });

  it("o Cancel apaga o erro", async () => {
    await clickCentered(byId(`tax-cancel-${ruleB}`));
    await errorIsGone("o erro deveria sumir ao cancelar a edição");
    // A seção continua montada (o erro não sumiu porque a tela saiu): B voltou ao modo de leitura.
    await byId(`tax-edit-${ruleB}`).waitForDisplayed({ timeout: 20_000 });
  });

  it("o Escape no campo apaga o erro", async () => {
    await saveBAndGetRefused();
    // O foco ficou no botão Save: volta ao campo antes do Escape.
    await byId(`tax-input-${ruleB}`).click();
    await browser.keys("Escape");
    await errorIsGone("o erro deveria sumir com o Escape no campo");
    await byId(`tax-edit-${ruleB}`).waitForDisplayed({ timeout: 20_000 });
  });

  it("começar a editar outra regra apaga o erro", async () => {
    await saveBAndGetRefused();
    await clickCentered(byId(`tax-edit-${ruleA}`));
    await errorIsGone("o erro deveria sumir ao começar a editar a regra A");
    await byId(`tax-input-${ruleA}`).waitForDisplayed({ timeout: 20_000 });
    await clickCentered(byId(`tax-cancel-${ruleA}`));
  });

  it("o Reset de outra regra mostra o erro do Reset, não o do Save que ficou na tela", async () => {
    // B volta a ser salva e recusada; A (fora de edição, com Reset) é resetada e recusada. Esse caminho não passa por
    // Cancel nem por Edit, então só o clear do próprio Reset o separa do erro do Save.
    await saveBAndGetRefused();
    await clickCentered(byId(`tax-reset-${ruleA}`));
    await waitForText(
      byId(ERROR),
      (text) => text.includes(RESET_BLOCKED),
      "o erro do Reset deveria aparecer ao resetar a regra A",
    );
  });

  it("salvar com sucesso apaga o erro (do Reset, que não é o da mutation do Save)", async () => {
    // O banco volta a aceitar as escritas; B ainda está em edição, com o erro do Reset na tela. O valor 18 é novo.
    sql("DROP TRIGGER block_tax_save");
    sql("DROP TRIGGER block_tax_reset");
    await byId(`tax-input-${ruleB}`).setValue("18");
    await byId(`tax-save-${ruleB}`).click();
    await waitForText(
      byId(`tax-value-${ruleB}`),
      (text) => text.includes("18"),
      "o valor salvo de B deveria aparecer na tela",
    );
    await errorIsGone("o erro deveria sumir depois de um Save com sucesso");
  });
});
