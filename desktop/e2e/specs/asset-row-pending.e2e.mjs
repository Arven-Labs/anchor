import { browser } from "@wdio/globals";
import { byId, enterWorkspace, pickOption, sql, waitForText } from "./helpers.mjs";

// P35, trava da linha: enquanto a estrela OU um select de Underlying está salvando, a estrela e todos os selects de
// Underlying da tabela ficam desabilitados (uma trava só, não uma por mutation). Sem isso, duas ações em voo podiam
// mostrar dois erros de linha ou fazer o observador da 2ª apagar o erro da 1ª.
//
// A janela de `isPending` dura milissegundos no uso real, então os gatilhos SQLite aqui SEGURAM o save: leem uma view
// com um CTE recursivo grande (o CTE direto no corpo do gatilho não é permitido; a view é). O tamanho é CPU e varia com
// o runner: o teste só precisa que o save dure mais que a asserção. A tela fica aberta entre os `it`, então depois da
// 1ª falha os seguintes caem em cascata: só a 1ª na ordem do log é atribuível.
// O que o spec prova é o atributo `disabled` (nativo do botão), não que um clique durante o save é ignorado.
// 15 M passos levaram ~1,65 s no sqlite local do revisor (janela estreita para amostrar a cada 100 ms); 40 M dão ~4 s.
const SLOW_STEPS = 40_000_000;

let assetEtf; // ABCD3: salvar a estrela dele demora
let bdrSlow; // BDRX34: salvar o Underlying dele demora
let bdrOther; // BDRY34: só observado (o select dele trava quando OUTRO salva)

const underlying = (id) => byId(`asset-underlying-${id}`);
const star = (id) => byId(`asset-star-${id}`);

// Os elementos vêm com nome, para o log dizer qual ficou habilitado (atribui a mutação sem rodar de novo). Guarda a
// leitura COMPLETA com menos habilitados: a última leitura já é depois de o save terminar (tudo habilitado) e não diz nada.
async function expectLocked(named, message) {
  let fewest = null;
  try {
    await browser.waitUntil(
      async () => {
        const enabled = [];
        for (const [name, element] of named) if (await element.isEnabled()) enabled.push(name);
        if (fewest === null || enabled.length < fewest.length) fewest = enabled;
        return enabled.length === 0;
      },
      { timeout: 15_000, interval: 100 },
    );
  } catch {
    throw new Error(`${message}; menos habilitados numa leitura: ${fewest === null ? "nenhuma leitura" : fewest.join(", ")}`);
  }
}

const allControls = () => [
  ["estrela ABCD3", star(assetEtf)],
  ["estrela BDRX34", star(bdrSlow)],
  ["estrela BDRY34", star(bdrOther)],
  ["select BDRX34", underlying(bdrSlow)],
  ["select BDRY34", underlying(bdrOther)],
];

// O fim do save: tudo volta a ficar habilitado (prova também que a trava solta, não fica presa).
async function expectAllUnlocked(message) {
  await browser.waitUntil(
    async () => {
      for (const [, element] of allControls()) {
        if (!(await element.isEnabled())) return false;
      }
      return true;
    },
    { timeout: 90_000, timeoutMsg: message },
  );
}

async function expectText(element, label, message) {
  await waitForText(element, (text) => text.includes(label), message);
}

describe("Anchor — trava da linha enquanto a estrela ou o Underlying salvam, na aba Assets, de ponta a ponta", () => {
  // Cada spec roda num app e num banco novos.
  it("semeia os ativos, instala os gatilhos lentos e abre a aba Assets", async () => {
    await enterWorkspace("E2E Asset Row Pending");
    const workspace = sql("SELECT id FROM workspace WHERE name = 'E2E Asset Row Pending'");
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
    bdrSlow = sql("SELECT id FROM assets WHERE ticker = 'BDRX34'");
    bdrOther = sql("SELECT id FROM assets WHERE ticker = 'BDRY34'");
    sql(
      "CREATE VIEW slow_view AS WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM n " +
        `WHERE i < ${SLOW_STEPS}) SELECT count(*) AS c FROM n`,
    );
    sql(`CREATE TRIGGER slow_underlying BEFORE UPDATE ON assets WHEN NEW.id = ${bdrSlow} BEGIN SELECT c FROM slow_view; END`);
    sql(
      `CREATE TRIGGER slow_star BEFORE INSERT ON asset_favorites WHEN NEW.asset_id = ${assetEtf} ` +
        "BEGIN SELECT c FROM slow_view; END",
    );
    await byId("nav-portfolio").click();
    await byId("portfolio-tab-assets").click();
    await expectText(underlying(bdrSlow), "Not specified", "o Underlying do BDRX34 deveria mostrar Not specified");
    await expectText(underlying(bdrOther), "Not specified", "o Underlying do BDRY34 deveria mostrar Not specified");
    await expectAllUnlocked("com nada salvando, estrelas e selects deveriam estar habilitados");
  });

  it("enquanto o Underlying de um BDR salva, as estrelas e todos os selects de Underlying travam, e soltam no fim", async () => {
    await pickOption(underlying(bdrSlow), "ETF (US)");
    await expectLocked(allControls(), "estrelas e selects de Underlying deveriam travar enquanto o Underlying salva");
    await expectAllUnlocked("a trava deveria soltar quando o Underlying terminar de salvar");
    await expectText(underlying(bdrSlow), "ETF (US)", "o Underlying do BDRX34 deveria mostrar o valor salvo");
  });

  it("enquanto a estrela salva, ela e os selects de Underlying travam, e soltam no fim", async () => {
    await star(assetEtf).click();
    await expectLocked(allControls(), "a estrela e os selects de Underlying deveriam travar enquanto a estrela salva");
    await expectAllUnlocked("a trava deveria soltar quando a estrela terminar de salvar");
    await browser.waitUntil(async () => (await star(assetEtf).getAttribute("aria-label")) === "Remove from favorites", {
      timeoutMsg: "a estrela do ABCD3 deveria virar favorita",
    });
  });
});
