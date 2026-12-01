import { $$, browser, expect } from "@wdio/globals";
import { byId, enterWorkspace, pickOption, snap, sql, textOf, waitForText } from "./helpers.mjs";

// `$$` devolve um objeto que não é iterável; `Array.from` dá a lista de verdade.
async function elementsOf(selector) {
  return Array.from(await $$(selector));
}

// Fechar o diálogo de transferência com Escape não limpa o rascunho (só o sucesso limpa): abrir de novo
// traz as contas, os valores e os custos de antes. Os testes de IOF partem de um diálogo sem custos nem valores.
async function openCleanTransferDialog() {
  await byId("transfer-new").click();
  while ((await elementsOf('[data-testid="transfer-cost-remove-0"]')).length > 0) {
    await byId("transfer-cost-remove-0").click();
  }
  await byId("transfer-amount-out").clearValue();
}

describe("Anchor — moeda por conta, de ponta a ponta", () => {
  // Fecha o diálogo de transferência que o teste deixou aberto, passe ou falhe. Sem isto, um teste que falha no meio
  // deixa o diálogo aberto, o `transfer-new` do próximo fica atrás dele e a falha vira cascata (PR #254: só a 1ª
  // falha de cada rodada era atribuível). Se o teste já fechou o diálogo (transferência gravada), não há o que fazer.
  afterEach(async () => {
    // O diálogo de editar os custos (ADR 0008) tem o mesmo problema: se o teste falhou com ele aberto, fecha.
    if ((await elementsOf('[data-testid="transfer-costs-submit"]')).length > 0) {
      await browser.keys("Escape");
      await browser.waitUntil(async () => (await elementsOf('[data-testid="transfer-costs-submit"]')).length === 0, {
        timeoutMsg: "o diálogo de editar custos deveria fechar com Escape ao fim do teste",
      });
    }
    if ((await elementsOf('[data-testid="transfer-amount-out"]')).length === 0) return;
    await browser.keys("Escape");
    await browser.waitUntil(async () => (await elementsOf('[data-testid="transfer-amount-out"]')).length === 0, {
      timeoutMsg: "o diálogo de transferência deveria fechar com Escape ao fim do teste",
    });
  });

  it("cria um Workspace e entra nele", async () => {
    await enterWorkspace("E2E Currency");
  });

  it("uma conta em BRL e outra em outra moeda aparecem com a moeda na lista", async () => {
    await byId("nav-finances").click();
    await byId("finances-tab-accounts").click();

    // Padrão do formulário: BRL.
    await byId("account-new").click();
    await byId("account-name").setValue("Nubank");
    await byId("account-holder").setValue("Me");
    await waitForText(
      byId("account-currency-select"),
      (text) => text.includes("BRL"),
      "a moeda padrão de uma conta nova deveria ser BRL",
    );
    await byId("account-create").click();

    // ARS e não USD/EUR: a lista abre alinhada ao BRL e os itens do topo ficam
    // cortados pela janela (mesmo motivo do caso de Settings → Currency).
    await byId("account-new").waitForClickable({ timeout: 20_000 });
    await byId("account-new").click();
    await byId("account-name").setValue("Banco Nación");
    await byId("account-holder").setValue("Me");
    await pickOption(byId("account-currency-select"), "ARS — Argentine Peso");
    await byId("account-create").click();

    await browser.waitUntil(async () => (await elementsOf('[data-testid="account-currency"]')).length === 2, {
      timeout: 20_000,
      timeoutMsg: "as duas contas deveriam aparecer na lista",
    });
    const cells = await elementsOf('[data-testid="account-currency"]');
    const currencies = await Promise.all(cells.map((cell) => textOf(cell)));
    expect(currencies.sort()).toEqual(["ARS", "BRL"]);
  });

  // Fase 35, entrega 8. A conta marcada "já na carteira" ganha o selo; o efeito no patrimônio é coberto
  // pelos testes de fluxo (Rust), aqui só o que a tela mostra e persiste.
  it("marcar a conta como já na carteira mostra o selo, e desmarcar o tira", async () => {
    expect((await elementsOf('[data-testid="account-mirrored-badge"]')).length).toBe(0);

    await byId("account-mirrored-toggle").click();
    await browser.waitUntil(async () => (await elementsOf('[data-testid="account-mirrored-badge"]')).length === 1, {
      timeout: 20_000,
      timeoutMsg: "a conta marcada deveria ganhar o selo 'In Portfolio'",
    });
    expect(await textOf(byId("account-mirrored-toggle"))).toBe("Count as cash");
    await snap("accounts-list-with-actions");

    await byId("account-mirrored-toggle").click();
    await browser.waitUntil(async () => (await elementsOf('[data-testid="account-mirrored-badge"]')).length === 0, {
      timeout: 20_000,
      timeoutMsg: "desmarcar deveria tirar o selo",
    });
  });

  it("uma transferência entre moedas vira uma linha só e mostra a taxa efetiva", async () => {
    await byId("finances-tab-transactions").click();
    await byId("transfer-new").click();

    await pickOption(byId("transfer-from"), "Nubank (Me) · BRL");
    await pickOption(byId("transfer-to"), "Banco Nación (Me) · ARS");
    await byId("transfer-amount-out").setValue("100");
    await byId("transfer-amount-in").setValue("18000");
    await waitForText(
      byId("transfer-rate"),
      (text) => text.includes("180.0000"),
      "a taxa efetiva (18000 ÷ 100) deveria aparecer no formulário",
    );
    await byId("transfer-submit").click();

    await waitForText(
      byId("transfer-value"),
      (text) => text === "100.00 BRL → 18000.00 ARS",
      "a transferência deveria aparecer como uma linha com saída e entrada",
    );
    // Uma linha só, não duas pernas.
    expect((await elementsOf('[data-testid="transfer-row"]')).length).toBe(1);
  });

  // Fase 33. A conta em ARS usa um par que nunca foi coletado (a ingestão fica
  // desligada no E2E), então a Home avisa em vez de converter em silêncio.
  it("a Home avisa que o câmbio de uma moeda em uso nunca foi coletado", async () => {
    await byId("nav-home").click();
    await waitForText(
      byId("fx-staleness-notice"),
      (text) => text.includes("ARS/BRL") && text.includes("never fetched"),
      "a Home deveria avisar que o par ARS/BRL nunca foi coletado",
    );
  });

  // Sessão 229. A conta em BRL ficou com -100 da transferência e a em ARS com 18.000 sem câmbio:
  // o widget soma só o que tem rota e conta o que ficou de fora.
  it("o widget da Home mostra o caixa na moeda base e conta a conta sem câmbio", async () => {
    await waitForText(
      byId("net-worth-widget-cash"),
      (text) => text === "BRL -100,00",
      "o caixa deveria somar só a conta em BRL (a de ARS não tem câmbio)",
    );
    await waitForText(
      byId("net-worth-widget-missing-fx"),
      (text) => text.includes("1 item is left out"),
      "o widget deveria contar a conta em ARS que ficou de fora",
    );
    await (await byId("net-worth-widget")).scrollIntoView({ block: "center" });
    await snap("home-net-worth-widget");
  });

  it("a lista de contas mostra o saldo com a moeda e o aviso de câmbio faltando", async () => {
    await byId("nav-finances").click();
    await byId("finances-tab-accounts").click();
    await waitForText(
      byId("account-list"),
      (text) => text.includes("ARS 18.000,00") && text.includes("no ARS/BRL rate") && text.includes("BRL -100,00"),
      "cada saldo deveria sair com o código da moeda, e a conta em ARS avisar que falta câmbio",
    );
    await snap("accounts-foreign-balance");
  });

  // Custos de transferência. Fica no fim: os testes acima conferem o saldo de -100 da 1ª transferência.
  it("uma transferência com IOF e tarifa mostra o custo total na linha única", async () => {
    await byId("nav-finances").click();
    await byId("finances-tab-transactions").click();
    await byId("transfer-new").click();

    await pickOption(byId("transfer-from"), "Nubank (Me) · BRL");
    await pickOption(byId("transfer-to"), "Banco Nación (Me) · ARS");
    await byId("transfer-amount-out").setValue("50");
    await byId("transfer-amount-in").setValue("9000");

    await byId("transfer-cost-add").click();
    await byId("transfer-cost-valor-0").setValue("0.30");
    await byId("transfer-cost-add").click();
    await pickOption(byId("transfer-cost-kind-1"), "Fee / remittance");
    await byId("transfer-cost-valor-1").setValue("4.70");
    await byId("transfer-submit").click();

    await waitForText(
      byId("transfer-costs-total"),
      (text) => text.includes("5.00 BRL"),
      "a linha da transferência deveria somar os custos (0,30 + 4,70) na moeda da origem",
    );
    // Os custos não viram linhas soltas: são 2 transferências, 2 linhas.
    expect((await elementsOf('[data-testid="transfer-row"]')).length).toBe(2);
  });

  // IOF sugerido por taxa digitada (sem alíquota de lei no app): valor enviado × taxa ÷ 100. A taxa 1,10
  // é só um número de exemplo do teste. O `afterEach` fecha o diálogo ao fim de cada caso.
  it("Calculate preenche o IOF com valor enviado × taxa e o valor segue editável", async () => {
    await byId("nav-finances").click();
    await byId("finances-tab-transactions").click();
    await byId("transfer-new").click();
    await pickOption(byId("transfer-from"), "Nubank (Me) · BRL");
    await pickOption(byId("transfer-to"), "Banco Nación (Me) · ARS");
    await byId("transfer-amount-out").setValue("1000");
    await byId("transfer-amount-in").setValue("180000");
    await byId("transfer-cost-add").click();

    await byId("transfer-cost-rate-0").setValue("1.10");
    await byId("transfer-cost-calc-0").click();
    expect(await byId("transfer-cost-valor-0").getValue()).toBe("11.00");

    // A sugestão não trava o campo: o usuário corrige para o que o extrato mostra.
    await byId("transfer-cost-valor-0").setValue("10.50");
    expect(await byId("transfer-cost-valor-0").getValue()).toBe("10.50");

    // Mudar o valor enviado não recalcula sozinho; só um novo clique.
    await byId("transfer-amount-out").setValue("2000");
    expect(await byId("transfer-cost-valor-0").getValue()).toBe("10.50");
    await byId("transfer-cost-calc-0").click();
    expect(await byId("transfer-cost-valor-0").getValue()).toBe("22.00");
  });

  it("o campo de taxa só existe no custo IOF, e Calculate desliga sem taxa ou sem valor enviado válidos", async () => {
    await openCleanTransferDialog();
    await pickOption(byId("transfer-from"), "Nubank (Me) · BRL");
    await pickOption(byId("transfer-to"), "Banco Nación (Me) · ARS");
    await byId("transfer-cost-add").click();

    // Sem valor enviado nem taxa.
    expect(await byId("transfer-cost-calc-0").isEnabled()).toBe(false);
    await byId("transfer-amount-out").setValue("1000");
    expect(await byId("transfer-cost-calc-0").isEnabled()).toBe(false);
    // Taxa zero e negativa não servem.
    await byId("transfer-cost-rate-0").setValue("0");
    expect(await byId("transfer-cost-calc-0").isEnabled()).toBe(false);
    await byId("transfer-cost-rate-0").setValue("-1");
    expect(await byId("transfer-cost-calc-0").isEnabled()).toBe(false);
    await byId("transfer-cost-rate-0").setValue("1.10");
    expect(await byId("transfer-cost-calc-0").isEnabled()).toBe(true);

    // Tarifa não tem taxa: o campo e o botão somem.
    await pickOption(byId("transfer-cost-kind-0"), "Fee / remittance");
    expect((await elementsOf('[data-testid="transfer-cost-rate-0"]')).length).toBe(0);
    expect((await elementsOf('[data-testid="transfer-cost-calc-0"]')).length).toBe(0);
  });

  it("com origem em moeda que não é BRL, o diálogo avisa que a base do IOF é o valor enviado", async () => {
    await openCleanTransferDialog();
    await pickOption(byId("transfer-from"), "Banco Nación (Me) · ARS");
    await pickOption(byId("transfer-to"), "Nubank (Me) · BRL");
    await byId("transfer-cost-add").click();
    await waitForText(
      byId("transfer-iof-base-hint"),
      (text) => text.includes("ARS") && text.includes("amount sent"),
      "origem em ARS: o aviso deveria dizer que a sugestão usa o valor enviado em ARS, e que o IOF incide sobre o valor em reais",
    );
  });

  it("transferir com o IOF calculado grava o custo e a linha mostra o total", async () => {
    await openCleanTransferDialog();
    await pickOption(byId("transfer-from"), "Nubank (Me) · BRL");
    await pickOption(byId("transfer-to"), "Banco Nación (Me) · ARS");
    await byId("transfer-amount-out").setValue("1000");
    await byId("transfer-amount-in").setValue("180000");
    await byId("transfer-cost-add").click();
    await byId("transfer-cost-rate-0").setValue("1.10");
    await byId("transfer-cost-calc-0").click();
    await byId("transfer-submit").click();

    // Há 2 linhas com custo (a da Sessão 386, 5,00, e esta, 11,00): procurar o 11,00 entre todas, não só na 1ª.
    await browser.waitUntil(
      async () => {
        const totals = await Promise.all(
          (await elementsOf('[data-testid="transfer-costs-total"]')).map((el) => el.getText()),
        );
        return totals.some((text) => text.includes("11.00 BRL"));
      },
      { timeout: 10000, timeoutMsg: "a linha da nova transferência deveria mostrar o IOF calculado (11,00 BRL)" },
    );
    expect((await elementsOf('[data-testid="transfer-row"]')).length).toBe(3);
  });

  // Spread estimado: a taxa efetiva (recebido ÷ enviado) contra uma referência. O spread já está dentro dos valores,
  // então é só informação: nada é gravado. O banco do E2E não tem histórico de câmbio (a Home avisa "never fetched"),
  // então a referência chega sempre digitada; a sugestão do histórico é coberta no backend (flow_tests.rs).
  // Números escolhidos para que % e valor não coincidam: efetiva 36000 ÷ 200 = 180; contra 190, 1 − 180/190 = 5,26%
  // (a fórmula invertida daria 5,56%) e 200 − 36000/190 = 10,53 BRL.
  async function fillSpreadTransfer({ out, incoming, reference }) {
    await openCleanTransferDialog();
    await pickOption(byId("transfer-from"), "Nubank (Me) · BRL");
    await pickOption(byId("transfer-to"), "Banco Nación (Me) · ARS");
    await byId("transfer-amount-out").setValue(out);
    await byId("transfer-amount-in").setValue(incoming);
    // `null` = não mexe no campo. Limpar um campo já digitado não serve: o `clearValue` do wdio não dispara o
    // `onChange` do React e o rascunho antigo continua valendo (a 1ª rodada do CI mostrou o spread de volta).
    if (reference !== null) await byId("transfer-reference").setValue(reference);
  }

  // Tem de rodar antes de qualquer digitação no campo: o rascunho só zera quando a transferência é gravada, e o
  // banco do E2E não tem histórico, então sem digitar a referência fica vazia. Não cobre "o usuário apagou o campo".
  it("sem referência o diálogo não mostra spread nem custo total", async () => {
    await fillSpreadTransfer({ out: "200", incoming: "36000", reference: null });
    expect(await byId("transfer-reference").getValue()).toBe("");
    expect((await elementsOf('[data-testid="transfer-spread"]')).length).toBe(0);
    expect((await elementsOf('[data-testid="transfer-total-cost"]')).length).toBe(0);
  });

  // Semeia o fechamento do dia do par BRLARS como o app o grava (código do par, tabela `stock_price_history`).
  // Roda antes de qualquer digitação na referência, pelo mesmo motivo do teste acima. O dia é o de hoje em UTC,
  // o mesmo que o diálogo usa como data padrão.
  it("com o câmbio do dia no histórico, a referência vem sugerida e o que o usuário digita vale mais", async () => {
    sql(
      "INSERT INTO stock_price_history (ticker, price_date, close_price, source, fetched_at) " +
        "VALUES ('BRLARS', date('now'), 190.0, 'test', '2026-01-01T00:00:00Z')",
    );
    await fillSpreadTransfer({ out: "200", incoming: "36000", reference: null });
    await browser.waitUntil(async () => (await byId("transfer-reference").getValue()) === "190.0000", {
      timeoutMsg: "a referência deveria vir sugerida do histórico (190,0000)",
    });
    await waitForText(
      byId("transfer-spread"),
      (text) => text.startsWith("Estimated spread: 5.26%") && text.includes("≈ 10.53 BRL"),
      "com a sugestão, o spread deveria aparecer sem ninguém digitar a referência",
    );
    await waitForText(
      byId("transfer-reference-hint"),
      (text) => text.includes("Suggested"),
      "o aviso deveria dizer que a referência foi sugerida",
    );

    // Digitar vale mais que a sugestão, e mudar o valor enviado não a traz de volta.
    await byId("transfer-reference").setValue("180");
    await waitForText(byId("transfer-spread"), (text) => text.includes("0.00%"), "efetiva 180 contra referência 180: 0,00%");
    await byId("transfer-amount-out").setValue("400");
    await waitForText(
      byId("transfer-spread"),
      (text) => text.includes("50.00%"),
      "efetiva 90 contra a referência digitada 180: 50,00% (não contra a sugestão 190)",
    );
    expect(await byId("transfer-reference").getValue()).toBe("180");
  });

  it("com a referência digitada, o diálogo mostra o spread estimado em % e em moeda de origem", async () => {
    await fillSpreadTransfer({ out: "200", incoming: "36000", reference: "190" });
    await waitForText(
      byId("transfer-spread"),
      (text) => text.startsWith("Estimated spread: 5.26%") && text.includes("≈ 10.53 BRL"),
      "o spread (1 − 180/190) deveria aparecer como 5,26% e 10,53 BRL, sem sinal de menos",
    );
  });

  it("o custo total estimado soma o spread e os custos explícitos da transferência", async () => {
    await fillSpreadTransfer({ out: "200", incoming: "36000", reference: "190" });
    await byId("transfer-cost-add").click();
    await byId("transfer-cost-valor-0").setValue("3.00");
    await waitForText(
      byId("transfer-total-cost"),
      (text) => text.includes("13.53 BRL"),
      "o custo total deveria ser 10,53 (spread) + 3,00 (IOF) = 13,53 BRL",
    );
  });

  it("a referência digitada continua ao mudar o valor enviado, e o spread acompanha", async () => {
    await fillSpreadTransfer({ out: "200", incoming: "36000", reference: "190" });
    await byId("transfer-amount-out").setValue("400");
    // Efetiva 36000 ÷ 400 = 90; contra 190, 1 − 90/190 = 52,63%.
    await waitForText(
      byId("transfer-spread"),
      (text) => text.includes("52.63%"),
      "mudar o valor enviado deveria recalcular o spread com a mesma referência",
    );
    expect(await byId("transfer-reference").getValue()).toBe("190");
  });

  // A referência gravada na transferência aparece como spread estimado na linha da lista (só informação: o saldo
  // não muda). Estes testes gravam de verdade e ficam por último; cada um usa a própria referência.
  async function spreadTexts() {
    return Promise.all((await elementsOf('[data-testid="transfer-row-spread"]')).map((el) => el.getText()));
  }

  async function saveSpreadTransfer(args) {
    await fillSpreadTransfer(args);
    await byId("transfer-submit").click();
  }

  it("gravar com a referência digitada mostra o spread estimado na linha, e só na linha que a tem", async () => {
    await saveSpreadTransfer({ out: "200", incoming: "36000", reference: "190" });
    await browser.waitUntil(async () => (await spreadTexts()).some((t) => t.startsWith("Estimated spread 5.26%")), {
      timeout: 10000,
      timeoutMsg: "a linha da nova transferência deveria mostrar 'Estimated spread 5.26%' (1 − 180/190)",
    });
    // As transferências dos testes anteriores foram gravadas sem referência: nenhuma delas mostra spread.
    expect((await spreadTexts()).length).toBe(1);
    expect((await elementsOf('[data-testid="transfer-row"]')).length).toBeGreaterThan(1);
  });

  it("a referência gravada é a que foi digitada naquela transferência", async () => {
    await saveSpreadTransfer({ out: "200", incoming: "36000", reference: "180" });
    // Mesmos valores, outra referência: efetiva 180 contra 180 é 0,00%, e a linha anterior segue com 5,26%.
    await browser.waitUntil(async () => (await spreadTexts()).some((t) => t.startsWith("Estimated spread 0.00%")), {
      timeout: 10000,
      timeoutMsg: "a nova linha deveria mostrar 'Estimated spread 0.00%' (referência 180)",
    });
    expect((await spreadTexts()).some((t) => t.startsWith("Estimated spread 5.26%"))).toBe(true);
  });

  it("recebido acima da referência aparece como melhor que a referência, sem sinal de menos", async () => {
    await saveSpreadTransfer({ out: "200", incoming: "40000", reference: "190" });
    // Efetiva 200 contra 190: 1 − 200/190 = −5,26%.
    await browser.waitUntil(
      async () => (await spreadTexts()).some((t) => t.startsWith("Better than the reference by 5.26%")),
      { timeout: 10000, timeoutMsg: "a linha deveria mostrar 'Better than the reference by 5.26%'" },
    );
  });

  // O usuário digita a referência numa transferência entre moedas e depois troca o destino por uma conta na mesma
  // moeda: o campo some, mas o valor digitado continua no estado. O backend recusa referência em mesma moeda, então o
  // diálogo não pode enviá-la. Cria uma 3ª conta (BRL), por isso vem depois dos testes que contam contas e só os
  // testes que usam essa 3ª conta (Itaú) vêm depois dele.
  it("trocar o destino para uma conta na mesma moeda grava a transferência sem a referência digitada", async () => {
    await byId("finances-tab-accounts").click();
    await byId("account-new").click();
    await byId("account-name").setValue("Itaú");
    await byId("account-holder").setValue("Me");
    await byId("account-create").click();
    await browser.waitUntil(async () => (await elementsOf('[data-testid="account-currency"]')).length === 3, {
      timeout: 20_000,
      timeoutMsg: "a 3ª conta (Itaú, BRL) deveria aparecer na lista",
    });
    await byId("finances-tab-transactions").click();

    const spreadsBefore = (await spreadTexts()).length;
    await fillSpreadTransfer({ out: "200", incoming: "36000", reference: "190" });
    await pickOption(byId("transfer-to"), "Itaú (Me) · BRL");
    await byId("transfer-submit").click();

    // Na mesma moeda a linha mostra só o valor enviado ("200.00 BRL"), sem "→".
    await browser.waitUntil(
      async () => {
        const values = await Promise.all(
          (await elementsOf('[data-testid="transfer-value"]')).map((el) => el.getText()),
        );
        return values.includes("200.00 BRL");
      },
      { timeout: 10000, timeoutMsg: "a transferência na mesma moeda deveria ser gravada (200.00 BRL)" },
    );
    // E nenhuma referência ficou gravada nela: a lista tem os mesmos spreads de antes.
    expect((await spreadTexts()).length).toBe(spreadsBefore);
  });

  // Editar o custo de uma transferência já feita (ADR 0008). O teste cria a sua transferência (10 BRL de Nubank para
  // Itaú, mesma moeda) com IOF 2 e tarifa 3 e acha a linha pelo valor "10.00 BRL", que nenhum outro teste usa.
  // Vem por último: precisa da conta Itaú criada no teste anterior.
  it("Edit costs troca os custos sem apagar a transferência e a linha mostra o novo total", async () => {
    // Sem Taxes e Fees na hora de criar: o backend as cria junto com a transferência, e a tela precisa reler a
    // lista de categorias (a que ela tem em cache é a de antes) para reconhecer o tipo dos custos. Sem isso o
    // "Edit costs" ficaria desabilitado com um aviso falso (auditoria do #362, I-1).
    sql("UPDATE general_transaction_categories SET nome = 'Old ' || nome WHERE nome IN ('Taxes', 'Fees')");
    await byId("finances-tab-transactions").click();
    await openCleanTransferDialog();
    await pickOption(byId("transfer-from"), "Nubank (Me) · BRL");
    await pickOption(byId("transfer-to"), "Itaú (Me) · BRL");
    await byId("transfer-amount-out").setValue("10");
    await byId("transfer-cost-add").click();
    await byId("transfer-cost-valor-0").setValue("2");
    await byId("transfer-cost-add").click();
    await pickOption(byId("transfer-cost-kind-1"), "Fee / remittance");
    await byId("transfer-cost-valor-1").setValue("3");
    await byId("transfer-submit").click();

    await waitForCostsTotal("10.00 BRL", "5.00 BRL", "a transferência deveria ser gravada com custos de 2 + 3");

    const editButton = (await transferRowByValue("10.00 BRL")).$('[data-testid="transfer-edit-costs"]');
    await browser.waitUntil(async () => await editButton.isEnabled(), {
      timeout: 15_000,
      timeoutMsg: "o Edit costs deveria habilitar quando as categorias novas (Taxes e Fees) chegam à lista",
    });
    await editButton.click();
    // O diálogo abre com os custos de hoje, na ordem em que foram gravados.
    expect(await byId("transfer-cost-valor-0").getValue()).toBe("2");
    expect(await byId("transfer-cost-valor-1").getValue()).toBe("3");
    // E o tipo de cada um vem da categoria (Taxes = IOF, Fees = tarifa), não só o valor.
    expect(await textOf(byId("transfer-cost-kind-0"))).toBe("IOF");
    expect(await textOf(byId("transfer-cost-kind-1"))).toBe("Fee / remittance");
    await byId("transfer-cost-valor-0").setValue("4.5");
    await byId("transfer-cost-remove-1").click();
    await byId("transfer-costs-submit").click();

    await browser.waitUntil(async () => (await elementsOf('[data-testid="transfer-costs-submit"]')).length === 0, {
      timeoutMsg: "o diálogo de editar custos deveria fechar depois de salvar",
    });
    await waitForCostsTotal("10.00 BRL", "4.50 BRL", "a linha deveria mostrar o novo total (só o IOF de 4,50)");

    // No banco: um custo só (4.5) e as duas pernas de 10 continuam; nada foi apagado junto.
    const saida = "(SELECT id FROM general_transactions WHERE transaction_type = 'transferencia_saida' AND valor = 10)";
    expect(sql(`SELECT group_concat(valor) FROM general_transactions WHERE transaction_type = 'despesa' AND transfer_id = ${saida}`)).toBe("4.5");
    expect(sql("SELECT count(*) FROM general_transactions WHERE transaction_type LIKE 'transferencia_%' AND valor = 10")).toBe("2");
    // O que ficou é o IOF: continua na categoria Taxes (o tipo não vira tarifa na ida e volta pela tela).
    expect(
      sql(
        `SELECT c.nome FROM general_transactions g JOIN general_transaction_categories c ON c.id = g.category_id WHERE g.transaction_type = 'despesa' AND g.transfer_id = ${saida}`,
      ),
    ).toBe("Taxes");
  });
});

// A linha "Transfer" cujo valor mostrado é exatamente `value` (ex.: "10.00 BRL"), ou `undefined`.
async function transferRowByValue(value) {
  for (const row of await elementsOf('[data-testid="transfer-row"]')) {
    const shown = row.$('[data-testid="transfer-value"]');
    if ((await shown.isExisting()) && (await textOf(shown)) === value) return row;
  }
  return undefined;
}

async function waitForCostsTotal(value, expectedTotal, message) {
  await browser.waitUntil(
    async () => {
      const row = await transferRowByValue(value);
      if (row === undefined) return false;
      const total = row.$('[data-testid="transfer-costs-total"]');
      return (await total.isExisting()) && (await textOf(total)).includes(expectedTotal);
    },
    { timeout: 15_000, timeoutMsg: message },
  );
}
