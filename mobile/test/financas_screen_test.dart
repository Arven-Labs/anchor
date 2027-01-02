import 'dart:async';
import 'dart:io';

import 'package:material_ui/material_ui.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:sqflite/sqflite.dart';

import 'package:anchor_mobile/data/db.dart';
import 'package:anchor_mobile/domain/fx_history.dart';
import 'package:anchor_mobile/domain/general_finance.dart';
import 'package:anchor_mobile/models/asset.dart';
import 'package:anchor_mobile/models/bank_account.dart';
import 'package:anchor_mobile/models/general_transaction.dart';
import 'package:anchor_mobile/models/general_transaction_category.dart';
import 'package:anchor_mobile/domain/liability.dart';
import 'package:anchor_mobile/models/liability.dart';
import 'package:anchor_mobile/models/loan.dart';
import 'package:anchor_mobile/screens/financas_loans_screen.dart';
import 'package:anchor_mobile/screens/financas_categories_screen.dart';
import 'package:anchor_mobile/screens/financas_liabilities_screen.dart';
import 'package:anchor_mobile/models/position.dart';
import 'package:anchor_mobile/screens/financas_screen.dart';
import 'package:anchor_mobile/screens/financas_transactions_screen.dart';
import 'package:anchor_mobile/services/general_finance_repository.dart';
import 'package:anchor_mobile/services/live_positions.dart';
import 'package:anchor_mobile/services/quote_exceptions.dart';
import 'package:anchor_mobile/l10n/app_localizations.dart';

import 'support/dialog_keyboard.dart';
import 'support/localized_app.dart';

// A aba de Finanças montada de verdade (SQLite ffi, sem rede).
void main() {
  final repository = GeneralFinanceRepository();
  late Directory dir;

  late AppLocalizations en;
  late AppLocalizations pt;

  setUpAll(() async {
    en = await AppLocalizations.delegate.load(const Locale('en'));
    pt = await AppLocalizations.delegate.load(const Locale('pt'));
  });

  setUp(() async {
    dir = await Directory.systemTemp.createTemp('anchor-financas-screen-');
    await databaseFactory.setDatabasesPath(dir.path);
    await AppDatabase.resetForTest();
  });

  tearDown(() async {
    await AppDatabase.resetForTest();
    await dir.delete(recursive: true);
  });

  Future<int> account(String nome, String currency) => repository
      .insertAccount(
        BankAccount(
          nome: nome,
          titular: 'Eu',
          currency: currency,
          createdAt: DateTime(2026, 1, 1),
        ),
      );

  Future<void> add(int id, GeneralTransactionType type, double valor, String date) =>
      repository.insertTransaction(
        GeneralTransaction(
          bankAccountId: id,
          type: type,
          valor: valor,
          date: date,
          createdAt: DateTime(2026, 1, 1),
        ),
      );

  group('helpers de texto', () {
    test('toIsoDay completa com zeros', () {
      expect(toIsoDay(DateTime(2026, 3, 9)), '2026-03-09');
      expect(toIsoDay(DateTime(987, 1, 2)), '0987-01-02');
    });

    test('parseAmount aceita vírgula e recusa zero, negativo e lixo', () {
      expect(parseAmount(' 12,5 '), 12.5);
      expect(parseAmount('1000'), 1000);
      expect(parseAmount('0'), isNull);
      expect(parseAmount('-3'), isNull);
      expect(parseAmount('abc'), isNull);
      expect(parseAmount('NaN'), isNull);
    });
  });

  // O SQLite ffi responde em tempo real, fora do relógio falso do teste: sonda até o
  // indicador de carregamento sair, em vez de esperar um tempo fixo.
  // A tela só fica pronta quando o resumo (patrimônio) aparece.
  // Idioma fixado em pt: as asserções são o texto que o app já mostrava (ADR 0001).
  Future<void> pumpScreen(
    WidgetTester tester, {
    Future<FxHistory> Function(String currency)? fetchFx,
    Future<FxHistory> Function(String currency, DateTime from)? fetchFxFrom,
    List<LivePositionRow> positions = const [],
    String locale = 'pt',
  }) async {
    await tester.pumpWidget(
      localizedApp(
        FinancasScreen(
          fetchFx: fetchFx ?? (_) async => throw QuoteNotFoundException('sem rede nos testes'),
          fetchFxFrom:
              fetchFxFrom ?? (_, _) async => throw QuoteNotFoundException('sem rede nos testes'),
          loadPositions: () async => positions,
        ),
        locale: locale,
      ),
    );
    for (var i = 0; i < 200; i++) {
      await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 25)));
      await tester.pump();
      if (find.byKey(const Key('financas-net-worth')).evaluate().isNotEmpty) return;
    }
    fail('a tela não terminou de carregar');
  }

  Text textOf(WidgetTester tester, String key) => tester.widget<Text>(find.byKey(Key(key)));

  // Espera algo que depende do SQLite real (fora do relógio falso) aparecer e deixa as
  // animações de rota terminarem.
  Future<void> waitFor(WidgetTester tester, Finder finder) async {
    for (var i = 0; i < 200; i++) {
      await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 25)));
      await tester.pump(const Duration(milliseconds: 50));
      if (finder.evaluate().isNotEmpty) break;
    }
    await tester.pumpAndSettle();
  }

  // Deixa a busca de câmbio do diálogo (futuro em memória, fora do relógio falso) terminar.
  Future<void> settleFetch(WidgetTester tester) async {
    await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 50)));
    await tester.pump();
  }

  testWidgets('sem conta, a aba avisa que não há nada cadastrado', (tester) async {
    await pumpScreen(tester);

    expect(find.text('Nenhuma conta cadastrada ainda.'), findsOneWidget);
  });

  testWidgets('cada conta mostra o saldo na moeda dela, sem lançamento futuro', (tester) async {
    late int usd;
    late int brl;
    await tester.runAsync(() async {
      usd = await account('Chase', 'USD');
      brl = await account('Nubank', 'BRL');
      await add(usd, GeneralTransactionType.receita, 100, '2026-01-02');
      await add(usd, GeneralTransactionType.despesa, 30, '2026-01-05');
      await add(usd, GeneralTransactionType.receita, 999, '2999-01-01'); // futuro
      await add(brl, GeneralTransactionType.despesa, 12.5, '2026-01-06');
    });
    await pumpScreen(tester);

    expect(textOf(tester, 'financas-balance-$usd').data, 'USD 70,00');
    expect(textOf(tester, 'financas-balance-$brl').data, 'BRL -12,50');
    expect(find.text('Chase'), findsOneWidget);
  });

  testWidgets('o patrimônio soma caixa e carteira na moeda base, e cada conta mostra o equivalente', (tester) async {
    late int usd;
    await tester.runAsync(() async {
      usd = await account('Chase', 'USD');
      final brl = await account('Nubank', 'BRL');
      await add(usd, GeneralTransactionType.receita, 100, '2026-01-02');
      await add(usd, GeneralTransactionType.despesa, 30, '2026-01-05');
      await add(brl, GeneralTransactionType.receita, 50, '2026-01-06');
    });

    await pumpScreen(
      tester,
      fetchFx: (currency) async => FxHistory([(DateTime.now(), currency == 'USD' ? 5.0 : 1.0)]),
      positions: [
        LivePositionRow(
          Position(
            asset: Asset(
              id: 1,
              ticker: 'AAPL',
              name: 'Apple',
              assetClass: AssetClass.acaoInternacional,
              currency: 'USD',
              createdAt: DateTime(2026, 1, 1),
            ),
            netQuantity: 2,
            averageBuyPrice: null,
          ),
          10, // US$ 20 de carteira
        ),
      ],
    );

    // Caixa: US$ 70 × 5 + R$ 50 = R$ 400. Carteira: US$ 20 × 5 = R$ 100.
    expect(textOf(tester, 'financas-cash').data, 'Caixa BRL 400,00');
    expect(textOf(tester, 'financas-portfolio').data, 'Carteira BRL 100,00');
    expect(textOf(tester, 'financas-net-worth').data, 'BRL 500,00');
    expect(textOf(tester, 'financas-equivalent-$usd').data, '≈ BRL 350,00');
    expect(find.byKey(const Key('financas-missing')), findsNothing);
    expect(find.byKey(const Key('financas-fx-banner')), findsNothing);
  });

  testWidgets('conta sem câmbio fica fora do patrimônio, é contada e o aviso nomeia a moeda', (tester) async {
    late int pyg;
    await tester.runAsync(() async {
      pyg = await account('Banco', 'PYG');
      final brl = await account('Nubank', 'BRL');
      await add(pyg, GeneralTransactionType.receita, 1000000, '2026-01-02');
      await add(brl, GeneralTransactionType.receita, 50, '2026-01-06');
    });

    await pumpScreen(tester); // o câmbio de teste sempre diz "sem dados"

    expect(textOf(tester, 'financas-cash').data, 'Caixa BRL 50,00');
    expect(textOf(tester, 'financas-missing').data, '1 item fora da soma por falta de câmbio ou cotação.');
    expect(textOf(tester, 'financas-fx-banner').data, fxUnavailableBanner(pt, {'PYG'}));
    expect(textOf(tester, 'financas-equivalent-$pyg').data, 'sem câmbio PYG/BRL');
    expect(textOf(tester, 'financas-balance-$pyg').data, 'PYG 1.000.000,00');
  });

  testWidgets('categorias: gasto do mês contra o limite, com aviso de estouro', (tester) async {
    late int cartao;
    late int mercado;
    late int lazer;
    final month = toIsoDay(DateTime.now()).substring(0, 7);
    await tester.runAsync(() async {
      cartao = await account('Nubank', 'BRL');
      mercado = await repository.insertCategory(
        GeneralTransactionCategory(
          nome: 'Mercado',
          limiteMensal: 500,
          createdAt: DateTime(2026, 1, 1),
        ),
      );
      lazer = await repository.insertCategory(
        GeneralTransactionCategory(
          nome: 'Lazer',
          limiteMensal: 1000,
          createdAt: DateTime(2026, 1, 1),
        ),
      );
      Future<void> spend(int category, double valor) => repository.insertTransaction(
        GeneralTransaction(
          bankAccountId: cartao,
          type: GeneralTransactionType.despesa,
          categoryId: category,
          valor: valor,
          date: '$month-01',
          createdAt: DateTime(2026, 1, 1),
        ),
      );
      await spend(mercado, 350);
      await spend(mercado, 250);
      await spend(lazer, 100);
    });

    await tester.pumpWidget(
      localizedApp(
        FinancasCategoriesScreen(
          base: 'BRL',
          ratesToBrl: const {},
          accounts: [
            BankAccount(
              id: cartao,
              nome: 'Nubank',
              titular: 'Eu',
              currency: 'BRL',
              createdAt: DateTime(2026, 1, 1),
            ),
          ],
        ),
      ),
    );
    for (var i = 0; i < 200; i++) {
      await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 25)));
      await tester.pump();
      if (find.byKey(Key('financas-category-spent-$mercado')).evaluate().isNotEmpty) break;
    }

    expect(textOf(tester, 'financas-category-spent-$mercado').data, 'BRL 600,00 de BRL 500,00');
    expect(textOf(tester, 'financas-category-over-$mercado').data, 'Estourou em BRL 100,00');
    expect(textOf(tester, 'financas-category-spent-$lazer').data, 'BRL 100,00 de BRL 1.000,00');
    expect(find.byKey(Key('financas-category-over-$lazer')), findsNothing);
  });

  // P37 d3: fixa o pior caso ALCANÇÁVEL da barra (`(spent / limit).clamp(0, 1)`): `spent` só soma
  // despesas positivas e o repositório recusa limite não finito ou <= 0, então o gasto chega no
  // máximo a Infinity (duas despesas de 1e308), que o `clamp` leva a 1,0. NaN (só viria de 0/0, com
  // limite 0 gravado fora do repositório) não é construído aqui: a ausência dele vem da leitura.
  testWidgets('categorias: gasto não finito enche a barra em 1,0 e a proporção normal continua', (
    tester,
  ) async {
    late int cartao;
    late int mercado;
    late int lazer;
    final hoje = DateTime(2026, 6, 15);
    final month = toIsoDay(hoje).substring(0, 7);
    await tester.runAsync(() async {
      cartao = await account('Nubank', 'BRL');
      mercado = await repository.insertCategory(
        GeneralTransactionCategory(
          nome: 'Mercado',
          limiteMensal: 500,
          createdAt: DateTime(2026, 1, 1),
        ),
      );
      lazer = await repository.insertCategory(
        GeneralTransactionCategory(
          nome: 'Lazer',
          limiteMensal: 1000,
          createdAt: DateTime(2026, 1, 1),
        ),
      );
      Future<void> spend(int category, double valor) => repository.insertTransaction(
        GeneralTransaction(
          bankAccountId: cartao,
          type: GeneralTransactionType.despesa,
          categoryId: category,
          valor: valor,
          date: '$month-01',
          createdAt: DateTime(2026, 1, 1),
        ),
      );
      await spend(mercado, 1e308);
      await spend(mercado, 1e308);
      await spend(lazer, 250);
    });

    await tester.pumpWidget(
      localizedApp(
        FinancasCategoriesScreen(
          base: 'BRL',
          ratesToBrl: const {},
          now: hoje,
          accounts: [
            BankAccount(
              id: cartao,
              nome: 'Nubank',
              titular: 'Eu',
              currency: 'BRL',
              createdAt: DateTime(2026, 1, 1),
            ),
          ],
        ),
      ),
    );
    for (var i = 0; i < 200; i++) {
      await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 25)));
      await tester.pump();
      if (find.byKey(Key('financas-category-spent-$mercado')).evaluate().isNotEmpty) break;
    }

    double? bar(int id) =>
        tester.widget<LinearProgressIndicator>(find.byKey(Key('financas-category-bar-$id'))).value;
    // premissa: o gasto de Mercado é de fato não finito (a tela o escreve como "BRL —", que NaN
    // também daria; quem separa Infinity de NaN é a barra em 1,0, já que NaN != 1,0)
    expect(textOf(tester, 'financas-category-spent-$mercado').data, 'BRL — de BRL 500,00');
    expect(textOf(tester, 'financas-category-over-$mercado').data, 'Estourou em BRL —');
    expect(bar(mercado), 1.0);
    expect(bar(lazer), 0.25);
    expect(tester.takeException(), isNull);
  });

  testWidgets('transferir move o saldo de uma conta para a outra', (tester) async {
    late int a;
    late int b;
    await tester.runAsync(() async {
      a = await account('Alfa', 'BRL');
      b = await account('Beta', 'BRL');
      await add(a, GeneralTransactionType.receita, 500, '2026-01-02');
    });
    await pumpScreen(tester);

    await tester.tap(find.byTooltip('Transferir'));
    await tester.pumpAndSettle();
    await tester.enterText(find.byKey(const Key('financas-transfer-out')), '120,5');
    await tester.tap(find.widgetWithText(FilledButton, 'Transferir'));
    await tester.pumpAndSettle();
    for (var i = 0; i < 200; i++) {
      await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 25)));
      await tester.pump();
      // Também espera o resumo: o spinner some quando a recarga termina.
      if (find.text('BRL 120,50').evaluate().isNotEmpty &&
          find.byType(CircularProgressIndicator).evaluate().isEmpty) {
        break;
      }
    }

    expect(textOf(tester, 'financas-balance-$a').data, 'BRL 379,50');
    expect(textOf(tester, 'financas-balance-$b').data, 'BRL 120,50');
  });

  testWidgets('transferir com IOF digitado debita a origem e grava o custo em Taxes', (tester) async {
    late int a;
    await tester.runAsync(() async {
      a = await account('Alfa', 'BRL');
      await account('Beta', 'BRL');
      await add(a, GeneralTransactionType.receita, 500, '2026-01-02');
    });
    await pumpScreen(tester);

    await tester.tap(find.byTooltip('Transferir'));
    await tester.pumpAndSettle();
    await tester.enterText(find.byKey(const Key('financas-transfer-out')), '120,5');
    await tester.tap(find.byKey(const Key('financas-transfer-cost-add')));
    await tester.pumpAndSettle();
    await tester.enterText(find.byKey(const Key('financas-transfer-cost-valor-0')), '0,38');
    // O botão só habilita no rebuild que o `onChanged` do campo pede: sem o frame, o toque pega o botão ainda desligado.
    await tester.pump();
    await tester.tap(find.widgetWithText(FilledButton, 'Transferir'));
    await tester.pumpAndSettle();
    for (var i = 0; i < 200; i++) {
      await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 25)));
      await tester.pump();
      if (find.text('BRL 379,12').evaluate().isNotEmpty &&
          find.byType(CircularProgressIndicator).evaluate().isEmpty) {
        break;
      }
    }

    late List<GeneralTransaction> txs;
    late List<GeneralTransactionCategory> categories;
    await tester.runAsync(() async {
      txs = await repository.listTransactions();
      categories = await repository.listCategories();
    });
    // Perna de saída, de entrada e o custo, mais a receita inicial: se vierem só os da receita, o diálogo não gravou.
    expect(txs, hasLength(4), reason: 'lançamentos gravados: $txs');
    expect(textOf(tester, 'financas-balance-$a').data, 'BRL 379,12');
    final cost = txs.singleWhere((t) => t.type == GeneralTransactionType.despesa);
    expect(cost.valor, 0.38);
    expect(categories.singleWhere((c) => c.id == cost.categoryId).nome, 'Taxes');
  });

  testWidgets('custo sem valor deixa o botão Transferir desligado até o campo ficar válido', (tester) async {
    await tester.runAsync(() async {
      await account('Alfa', 'BRL');
      await account('Beta', 'BRL');
    });
    await pumpScreen(tester);

    await tester.tap(find.byTooltip('Transferir'));
    await tester.pumpAndSettle();
    await tester.enterText(find.byKey(const Key('financas-transfer-out')), '10');
    await tester.tap(find.byKey(const Key('financas-transfer-cost-add')));
    await tester.pumpAndSettle();

    FilledButton submit() => tester.widget<FilledButton>(find.widgetWithText(FilledButton, 'Transferir'));
    expect(submit().onPressed, isNull);

    await tester.enterText(find.byKey(const Key('financas-transfer-cost-valor-0')), '1');
    await tester.pump();
    expect(submit().onPressed, isNotNull);
  });

  group('IOF sugerido por taxa digitada', () {
    Future<void> openWithIofCost(WidgetTester tester, {String sent = '1000'}) async {
      await tester.tap(find.byTooltip('Transferir'));
      await tester.pumpAndSettle();
      if (sent.isNotEmpty) {
        await tester.enterText(find.byKey(const Key('financas-transfer-out')), sent);
      }
      // O diálogo em moedas diferentes ganhou o campo da referência e rola: o botão pode estar fora da vista.
      await tester.ensureVisible(find.byKey(const Key('financas-transfer-cost-add')));
      await tester.tap(find.byKey(const Key('financas-transfer-cost-add')));
      await tester.pumpAndSettle();
    }

    Future<void> twoBrlAccounts(WidgetTester tester) async {
      await tester.runAsync(() async {
        await account('Alfa', 'BRL');
        await account('Beta', 'BRL');
      });
      await pumpScreen(tester);
    }

    Finder calc() => find.byKey(const Key('financas-transfer-cost-calc-0'));
    Finder rateField() => find.byKey(const Key('financas-transfer-cost-rate-0'));
    Finder valueField() => find.byKey(const Key('financas-transfer-cost-valor-0'));
    String valueText(WidgetTester tester) => tester.widget<TextField>(valueField()).controller!.text;

    testWidgets('Calcular preenche o valor com enviado x taxa / 100', (tester) async {
      await twoBrlAccounts(tester);
      await openWithIofCost(tester);
      await tester.enterText(rateField(), '0,38');
      await tester.pump();
      await tester.tap(calc());
      await tester.pump();
      expect(valueText(tester), '3,80');
    });

    testWidgets('Calcular fica desligado sem taxa e sem valor enviado', (tester) async {
      await twoBrlAccounts(tester);
      await openWithIofCost(tester, sent: '');
      await tester.enterText(rateField(), '0,38');
      await tester.pump();
      expect(tester.widget<OutlinedButton>(calc()).onPressed, isNull, reason: 'sem valor enviado');

      await tester.enterText(find.byKey(const Key('financas-transfer-out')), '500');
      await tester.pump();
      expect(tester.widget<OutlinedButton>(calc()).onPressed, isNotNull);

      await tester.enterText(rateField(), '');
      await tester.pump();
      expect(tester.widget<OutlinedButton>(calc()).onPressed, isNull, reason: 'sem taxa');
      await tester.enterText(rateField(), '0');
      await tester.pump();
      expect(tester.widget<OutlinedButton>(calc()).onPressed, isNull, reason: 'taxa zero');
    });

    testWidgets('o valor sugerido segue editável e não recalcula sozinho', (tester) async {
      await twoBrlAccounts(tester);
      await openWithIofCost(tester);
      await tester.enterText(rateField(), '0,38');
      await tester.pump();
      await tester.tap(calc());
      await tester.pump();
      await tester.enterText(find.byKey(const Key('financas-transfer-out')), '2000');
      await tester.pump();
      expect(valueText(tester), '3,80', reason: 'mudar o enviado não recalcula');
      await tester.enterText(valueField(), '5');
      await tester.pump();
      expect(valueText(tester), '5');
    });

    testWidgets('tarifa não tem campo de taxa nem botão', (tester) async {
      await twoBrlAccounts(tester);
      await openWithIofCost(tester);
      expect(rateField(), findsOneWidget);
      await tester.tap(find.byKey(const Key('financas-transfer-cost-kind-0')));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Tarifa / remessa').last);
      await tester.pumpAndSettle();
      expect(rateField(), findsNothing);
      expect(calc(), findsNothing);
    });

    testWidgets('origem fora do BRL mostra o aviso da base; origem BRL não', (tester) async {
      await tester.runAsync(() async {
        // As contas vêm ordenadas por nome e a origem é a primeira: a USD tem de ordenar antes.
        await account('Alfa', 'USD');
        await account('Beta', 'BRL');
      });
      await pumpScreen(tester);
      await openWithIofCost(tester);
      expect(find.byKey(const Key('financas-transfer-iof-base-hint')), findsOneWidget);
    });

    testWidgets('origem BRL não mostra o aviso da base', (tester) async {
      await twoBrlAccounts(tester);
      await openWithIofCost(tester);
      expect(find.byKey(const Key('financas-transfer-iof-base-hint')), findsNothing);
    });

    testWidgets('transferir com o IOF calculado grava só o valor, em Taxes', (tester) async {
      late int a;
      await tester.runAsync(() async {
        a = await account('Alfa', 'BRL');
        await account('Beta', 'BRL');
        await add(a, GeneralTransactionType.receita, 500, '2026-01-02');
      });
      await pumpScreen(tester);
      await openWithIofCost(tester, sent: '120,5');
      await tester.enterText(rateField(), '0,38');
      await tester.pump();
      await tester.tap(calc());
      await tester.pump();
      await tester.tap(find.widgetWithText(FilledButton, 'Transferir'));
      await tester.pumpAndSettle();
      for (var i = 0; i < 200; i++) {
        await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 25)));
        await tester.pump();
        if (find.byType(CircularProgressIndicator).evaluate().isEmpty &&
            find.text('BRL 379,04').evaluate().isNotEmpty) {
          break;
        }
      }

      late List<GeneralTransaction> txs;
      late List<GeneralTransactionCategory> categories;
      await tester.runAsync(() async {
        txs = await repository.listTransactions();
        categories = await repository.listCategories();
      });
      expect(txs, hasLength(4), reason: 'lançamentos gravados: $txs');
      final cost = txs.singleWhere((t) => t.type == GeneralTransactionType.despesa);
      expect(cost.valor, 0.46);
      expect(categories.singleWhere((c) => c.id == cost.categoryId).nome, 'Taxes');
      // 500 - 120,50 enviados - 0,46 de IOF.
      expect(textOf(tester, 'financas-balance-$a').data, 'BRL 379,04');
    });
  });

  group('conciliar saldo', () {
    Future<int> openReconcile(WidgetTester tester) async {
      late int id;
      await tester.runAsync(() async {
        id = await account('Porquinho', 'BRL');
        await add(id, GeneralTransactionType.receita, 500, '2026-01-02');
      });
      await pumpScreen(tester);
      await tester.tap(find.byType(PopupMenuButton<String>));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Conciliar saldo'));
      // O diálogo só abre depois de ler os lançamentos no SQLite (I/O real, fora do relógio falso).
      for (var i = 0; i < 200; i++) {
        await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 25)));
        await tester.pump();
        if (find.byKey(const Key('financas-reconcile-balance')).evaluate().isNotEmpty) break;
      }
      await tester.pumpAndSettle();
      return id;
    }

    Future<void> waitBalance(WidgetTester tester, int id, String text) async {
      for (var i = 0; i < 200; i++) {
        await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 25)));
        await tester.pump();
        if (find.byType(CircularProgressIndicator).evaluate().isEmpty &&
            textOf(tester, 'financas-balance-$id').data == text) {
          break;
        }
      }
    }

    bool confirmEnabled(WidgetTester tester) =>
        tester.widget<FilledButton>(find.byKey(const Key('financas-reconcile-confirm'))).onPressed != null;

    testWidgets('rendimento: banco 512,50 contra 500,00 mostra a prévia e lança 12,50', (tester) async {
      final id = await openReconcile(tester);

      await tester.enterText(find.byKey(const Key('financas-reconcile-balance')), '512,50');
      await tester.pump();

      expect(textOf(tester, 'financas-reconcile-ledger').data, 'Saldo dos lançamentos nessa data: BRL 500,00');
      expect(textOf(tester, 'financas-reconcile-difference').data, 'Rendimento a lançar: BRL 12,50');
      expect(confirmEnabled(tester), isTrue);

      await tester.tap(find.byKey(const Key('financas-reconcile-confirm')));
      await tester.pumpAndSettle();
      await waitBalance(tester, id, 'BRL 512,50');

      expect(textOf(tester, 'financas-balance-$id').data, 'BRL 512,50');
    });

    testWidgets('rendimento com banco 480,00 contra 500,00 avisa e não deixa lançar', (tester) async {
      await openReconcile(tester);

      await tester.enterText(find.byKey(const Key('financas-reconcile-balance')), '480');
      await tester.pump();

      expect(find.byKey(const Key('financas-reconcile-negative')), findsOneWidget);
      expect(confirmEnabled(tester), isFalse);
    });

    testWidgets('ajuste de saldo aceita a diferença negativa e baixa o saldo para 480,00', (tester) async {
      final id = await openReconcile(tester);

      await tester.enterText(find.byKey(const Key('financas-reconcile-balance')), '480');
      await tester.tap(find.byKey(const Key('financas-reconcile-adjustment')));
      await tester.pump();

      expect(find.byKey(const Key('financas-reconcile-negative')), findsNothing);
      expect(find.byKey(const Key('financas-reconcile-difference')), findsOneWidget);
      expect(confirmEnabled(tester), isTrue);

      await tester.tap(find.byKey(const Key('financas-reconcile-confirm')));
      await tester.pumpAndSettle();
      await waitBalance(tester, id, 'BRL 480,00');

      expect(textOf(tester, 'financas-balance-$id').data, 'BRL 480,00');
    });

    testWidgets('sem digitar o saldo não há prévia e o botão fica desligado', (tester) async {
      await openReconcile(tester);

      expect(find.byKey(const Key('financas-reconcile-difference')), findsNothing);
      expect(confirmEnabled(tester), isFalse);
    });
  });

  testWidgets('transferir com uma conta só avisa e não abre o diálogo', (tester) async {
    await tester.runAsync(() => account('Alfa', 'BRL'));
    await pumpScreen(tester);

    await tester.tap(find.byTooltip('Transferir'));
    await tester.pump();

    expect(find.text('Cadastre duas contas para transferir.'), findsOneWidget);
    expect(find.byKey(const Key('financas-transfer-out')), findsNothing);
  });

  testWidgets('em moedas diferentes o diálogo pede o que saiu e o que chegou, e mostra a taxa', (tester) async {
    await tester.runAsync(() async {
      await account('Alfa', 'BRL');
      await account('Beta', 'USD');
    });
    await pumpScreen(tester);

    await tester.tap(find.byTooltip('Transferir'));
    await tester.pumpAndSettle();
    expect(find.byKey(const Key('financas-transfer-in')), findsOneWidget);
    await tester.enterText(find.byKey(const Key('financas-transfer-out')), '520');
    await tester.enterText(find.byKey(const Key('financas-transfer-in')), '100');
    await tester.pump();

    // A taxa segue o idioma: em pt a vírgula (antes saía "0.1923", com ponto).
    expect(find.textContaining('Taxa efetiva: 1 BRL = 0,1923 USD'), findsOneWidget);
  });

  group('spread estimado da transferência', () {
    // Série em reais com um ponto só, no dia pedido (a taxa de referência vem das pernas MOEDA/BRL).
    Future<FxHistory> Function(String, DateTime) series(Map<String, double> brlPerUnit, {int daysAgo = 0}) =>
        (currency, from) async {
          final rate = brlPerUnit[currency];
          if (rate == null) throw QuoteNotFoundException('sem série de $currency');
          return FxHistory([(DateTime.now().subtract(Duration(days: daysAgo)), rate)]);
        };

    // Contas BRL e USD (nessa ordem: o diálogo abre de BRL para USD) e o diálogo aberto, com a busca já resolvida.
    Future<void> openBrlToUsd(
      WidgetTester tester, {
      Future<FxHistory> Function(String, DateTime)? fetchFxFrom,
      List<(String, String)> extraAccounts = const [],
    }) async {
      await tester.runAsync(() async {
        await account('Alfa', 'BRL');
        await account('Beta', 'USD');
        for (final (nome, currency) in extraAccounts) {
          await account(nome, currency);
        }
      });
      await pumpScreen(tester, fetchFxFrom: fetchFxFrom);
      await tester.tap(find.byTooltip('Transferir'));
      await tester.pumpAndSettle();
      await settleFetch(tester);
    }

    Future<void> fill(WidgetTester tester, String out, String incoming) async {
      await tester.enterText(find.byKey(const Key('financas-transfer-out')), out);
      await tester.enterText(find.byKey(const Key('financas-transfer-in')), incoming);
      await tester.pump();
    }

    String referenceText(WidgetTester tester) =>
        tester.widget<TextField>(find.byKey(const Key('financas-transfer-reference'))).controller!.text;

    testWidgets('com a referência sugerida pelo Yahoo, mostra o spread em % e na moeda de origem', (tester) async {
      // US$ 1 = R$ 5,00, então 1 BRL = 0,2 USD.
      await openBrlToUsd(tester, fetchFxFrom: series({'USD': 5.0}));

      expect(referenceText(tester), '0,2000');
      expect(find.textContaining('Sugerida pelo fechamento diário'), findsOneWidget);

      await fill(tester, '1000', '190');
      expect(
        textOf(tester, 'financas-transfer-spread').data,
        'Spread estimado: 5,00% (≈ 50,00 BRL, já dentro dos valores)',
      );
    });

    testWidgets('sem rede o campo fica vazio e não há spread, mas dá para digitar a referência', (tester) async {
      await openBrlToUsd(tester);

      expect(referenceText(tester), isEmpty);
      await fill(tester, '1000', '190');
      expect(find.byKey(const Key('financas-transfer-spread')), findsNothing);
      expect(find.textContaining('Sugerida pelo fechamento diário'), findsNothing);

      await tester.enterText(find.byKey(const Key('financas-transfer-reference')), '0,2');
      await tester.pump();
      expect(
        textOf(tester, 'financas-transfer-spread').data,
        'Spread estimado: 5,00% (≈ 50,00 BRL, já dentro dos valores)',
      );
      expect(find.textContaining('Usada só para estimar o spread'), findsOneWidget);
    });

    testWidgets('digitar a referência troca a dica e passa a valer sobre a sugerida', (tester) async {
      await openBrlToUsd(tester, fetchFxFrom: series({'USD': 5.0}));
      await fill(tester, '1000', '190');

      await tester.enterText(find.byKey(const Key('financas-transfer-reference')), '0,19');
      await tester.pump();

      expect(find.textContaining('Sugerida pelo fechamento diário'), findsNothing);
      expect(find.textContaining('Usada só para estimar o spread'), findsOneWidget);
      expect(
        textOf(tester, 'financas-transfer-spread').data,
        'Spread estimado: 0,00% (≈ 0,00 BRL, já dentro dos valores)',
      );
    });

    testWidgets('recebendo mais que a referência, o texto diz que foi melhor', (tester) async {
      await openBrlToUsd(tester, fetchFxFrom: series({'USD': 5.0}));
      await fill(tester, '1000', '210');

      expect(
        textOf(tester, 'financas-transfer-spread').data,
        'Melhor que a referência em 5,00% (≈ 50,00 BRL)',
      );
    });

    testWidgets('custo digitado entra no custo total estimado (spread + custos)', (tester) async {
      await openBrlToUsd(tester, fetchFxFrom: series({'USD': 5.0}));
      await fill(tester, '1000', '190');
      expect(find.byKey(const Key('financas-transfer-total-cost')), findsNothing);

      await tester.ensureVisible(find.byKey(const Key('financas-transfer-cost-add')));
      await tester.tap(find.byKey(const Key('financas-transfer-cost-add')));
      await tester.pump();
      await tester.enterText(find.byKey(const Key('financas-transfer-cost-valor-0')), '5');
      await tester.pump();

      expect(
        textOf(tester, 'financas-transfer-total-cost').data,
        'Custo total estimado: 55,00 BRL (spread + custos)',
      );
    });

    testWidgets('custo total com spread negativo soma o ganho e o custo, como no desktop', (tester) async {
      await openBrlToUsd(tester, fetchFxFrom: series({'USD': 5.0}));
      await fill(tester, '1000', '210');
      await tester.ensureVisible(find.byKey(const Key('financas-transfer-cost-add')));
      await tester.tap(find.byKey(const Key('financas-transfer-cost-add')));
      await tester.pump();
      await tester.enterText(find.byKey(const Key('financas-transfer-cost-valor-0')), '5');
      await tester.pump();

      expect(
        textOf(tester, 'financas-transfer-total-cost').data,
        'Custo total estimado: -45,00 BRL (spread + custos)',
      );
    });

    testWidgets('ponto a mais de 3 dias da data não vira sugestão', (tester) async {
      await openBrlToUsd(tester, fetchFxFrom: series({'USD': 5.0}, daysAgo: 10));

      expect(referenceText(tester), isEmpty);
      await fill(tester, '1000', '190');
      expect(find.byKey(const Key('financas-transfer-spread')), findsNothing);
    });

    testWidgets('na mesma moeda não há referência nem spread', (tester) async {
      await tester.runAsync(() async {
        await account('Alfa', 'BRL');
        await account('Beta', 'BRL');
      });
      await pumpScreen(tester, fetchFxFrom: series({'USD': 5.0}));
      await tester.tap(find.byTooltip('Transferir'));
      await tester.pumpAndSettle();
      await settleFetch(tester);

      expect(find.byKey(const Key('financas-transfer-reference')), findsNothing);
      await tester.enterText(find.byKey(const Key('financas-transfer-out')), '100');
      await tester.pump();
      expect(find.byKey(const Key('financas-transfer-spread')), findsNothing);
    });

    // Salva a transferência do diálogo aberto e espera as pernas chegarem ao banco real.
    Future<List<GeneralTransaction>> saveAndRead(WidgetTester tester, int legs) async {
      await tester.tap(find.widgetWithText(FilledButton, 'Transferir'));
      await tester.pumpAndSettle();
      for (var i = 0; i < 200; i++) {
        final all = await tester.runAsync(() => repository.listTransactions());
        if (all!.length >= legs) return all;
        await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 25)));
        await tester.pump();
      }
      fail('a transferência não chegou ao banco');
    }

    Future<void> openAccountList(WidgetTester tester, String nome) async {
      final accounts = (await tester.runAsync(() => repository.listAccounts()))!;
      // A chave força um `State` novo por conta: sem ela o Flutter reaproveita o da conta anterior
      // (mesmo tipo, mesma posição), `initState` não roda de novo e a lista seria a da conta antiga.
      await tester.pumpWidget(
        localizedApp(
          FinancasTransactionsScreen(
            key: ValueKey(nome),
            account: accounts.singleWhere((a) => a.nome == nome),
          ),
        ),
      );
      await waitFor(tester, find.byKey(const Key('financas-account-balance')));
    }

    const spreadOf5 = 'Spread estimado: 5,00% (≈ 50,00 BRL, já dentro dos valores)';

    testWidgets('salvar com a referência sugerida a grava na saída e a lista mostra o spread nas duas contas', (
      tester,
    ) async {
      await openBrlToUsd(tester, fetchFxFrom: series({'USD': 5.0}));
      await fill(tester, '1000', '190');

      final all = await saveAndRead(tester, 2);
      final out = all.singleWhere((t) => t.type == GeneralTransactionType.transferenciaSaida);
      final incoming = all.singleWhere((t) => t.type == GeneralTransactionType.transferenciaEntrada);
      expect(out.fxReferenceRate, closeTo(0.2, 1e-9));
      expect(incoming.fxReferenceRate, isNull);

      // O spread é uma linha do subtítulo, junto do tipo e da data: procura por trecho.
      await openAccountList(tester, 'Alfa');
      expect(find.textContaining(spreadOf5), findsOneWidget);
      await openAccountList(tester, 'Beta');
      expect(find.textContaining(spreadOf5), findsOneWidget);
    });

    testWidgets('a referência digitada é a que fica gravada', (tester) async {
      await openBrlToUsd(tester, fetchFxFrom: series({'USD': 5.0}));
      await fill(tester, '1000', '190');
      await tester.enterText(find.byKey(const Key('financas-transfer-reference')), '0,19');
      await tester.pump();

      final all = await saveAndRead(tester, 2);

      final out = all.singleWhere((t) => t.type == GeneralTransactionType.transferenciaSaida);
      expect(out.fxReferenceRate, closeTo(0.19, 1e-9));
    });

    testWidgets('sem referência a transferência salva sem spread e a lista não o mostra', (tester) async {
      await openBrlToUsd(tester);
      await fill(tester, '1000', '190');

      final all = await saveAndRead(tester, 2);

      expect(all.every((t) => t.fxReferenceRate == null), isTrue);
      await openAccountList(tester, 'Alfa');
      expect(find.textContaining('Spread estimado'), findsNothing);
      expect(find.textContaining('Melhor que a referência'), findsNothing);
    });

    testWidgets('referência digitada zero não impede a transferência e não é gravada', (tester) async {
      await openBrlToUsd(tester);
      await fill(tester, '1000', '190');
      await tester.enterText(find.byKey(const Key('financas-transfer-reference')), '0');
      await tester.pump();

      final all = await saveAndRead(tester, 2);

      expect(all.every((t) => t.fxReferenceRate == null), isTrue);
    });

    testWidgets('na lista, recebendo mais que a referência o texto diz que foi melhor', (tester) async {
      await openBrlToUsd(tester, fetchFxFrom: series({'USD': 5.0}));
      await fill(tester, '1000', '210');

      await saveAndRead(tester, 2);

      await openAccountList(tester, 'Alfa');
      expect(find.textContaining('Melhor que a referência em 5,00% (≈ 50,00 BRL)'), findsOneWidget);
    });

    testWidgets('trocar a conta de destino busca a referência do novo par', (tester) async {
      await openBrlToUsd(
        tester,
        fetchFxFrom: series({'USD': 5.0, 'EUR': 6.0}),
        extraAccounts: [('Gama', 'EUR')],
      );
      expect(referenceText(tester), '0,2000');

      await tester.tap(find.byKey(const Key('financas-transfer-to')));
      await tester.pumpAndSettle();
      await tester.tap(find.textContaining('Gama').last);
      await tester.pumpAndSettle();
      await settleFetch(tester);

      expect(referenceText(tester), '0,1667', reason: '1 BRL = 1/6 EUR');
    });

    testWidgets('a referência digitada vale só para o par: trocar o destino volta à sugestão', (tester) async {
      await openBrlToUsd(
        tester,
        fetchFxFrom: series({'USD': 5.0, 'EUR': 6.0}),
        extraAccounts: [('Gama', 'EUR')],
      );
      await tester.enterText(find.byKey(const Key('financas-transfer-reference')), '0,25');
      await tester.pump();

      await tester.tap(find.byKey(const Key('financas-transfer-to')));
      await tester.pumpAndSettle();
      await tester.tap(find.textContaining('Gama').last);
      await tester.pumpAndSettle();
      await settleFetch(tester);

      expect(referenceText(tester), '0,1667');
    });

    testWidgets('trocar a conta de origem busca a referência do novo par', (tester) async {
      await openBrlToUsd(
        tester,
        fetchFxFrom: series({'USD': 5.0, 'EUR': 6.0}),
        extraAccounts: [('Gama', 'EUR')],
      );
      expect(referenceText(tester), '0,2000');

      await tester.tap(find.byKey(const Key('financas-transfer-from')));
      await tester.pumpAndSettle();
      await tester.tap(find.textContaining('Gama').last);
      await tester.pumpAndSettle();
      await settleFetch(tester);

      expect(referenceText(tester), '1,2000', reason: '1 EUR = R\$ 6,00 e 1 USD = R\$ 5,00');
    });

    testWidgets('resposta atrasada de outro par não sobrescreve a referência', (tester) async {
      final slowUsd = Completer<FxHistory>();
      await openBrlToUsd(
        tester,
        fetchFxFrom: (currency, from) => currency == 'USD'
            ? slowUsd.future
            : Future.value(FxHistory([(DateTime.now(), 6.0)])),
        extraAccounts: [('Gama', 'EUR')],
      );
      expect(referenceText(tester), isEmpty, reason: 'a série do USD ainda não chegou');

      await tester.tap(find.byKey(const Key('financas-transfer-to')));
      await tester.pumpAndSettle();
      await tester.tap(find.textContaining('Gama').last);
      await tester.pumpAndSettle();
      await settleFetch(tester);
      expect(referenceText(tester), '0,1667');

      slowUsd.complete(FxHistory([(DateTime.now(), 5.0)]));
      await settleFetch(tester);

      expect(referenceText(tester), '0,1667', reason: 'a resposta do par antigo (BRL→USD, 0,2000) foi descartada');
    });

    testWidgets('busca só moedas que não são o real, a partir de 3 dias antes da data', (tester) async {
      final calls = <(String, DateTime)>[];
      await openBrlToUsd(
        tester,
        fetchFxFrom: (currency, since) async {
          calls.add((currency, since));
          return FxHistory([(DateTime.now(), 5.0)]);
        },
      );

      expect([for (final call in calls) call.$1], ['USD']);
      expect(
        toIsoDay(calls.single.$2),
        toIsoDay(DateTime.now().subtract(const Duration(days: 3))),
      );
    });

    testWidgets('resíduo de ponto flutuante não vira "-0,00" no valor do spread', (tester) async {
      // 100 enviados, 115 recebidos, referência 1,15: o percentual dá 0 exato e o valor dá -1,4e-14.
      await openBrlToUsd(tester);
      await fill(tester, '100', '115');
      await tester.enterText(find.byKey(const Key('financas-transfer-reference')), '1,15');
      await tester.pump();

      expect(
        textOf(tester, 'financas-transfer-spread').data,
        'Spread estimado: 0,00% (≈ 0,00 BRL, já dentro dos valores)',
      );
    });

    testWidgets('em inglês, os textos e o decimal seguem o idioma', (tester) async {
      await tester.runAsync(() async {
        await account('Alfa', 'BRL');
        await account('Beta', 'USD');
      });
      await pumpScreen(tester, locale: 'en', fetchFxFrom: series({'USD': 5.0}));
      await tester.tap(find.byTooltip('Transfer'));
      await tester.pumpAndSettle();
      await settleFetch(tester);
      await fill(tester, '1000', '190');

      expect(referenceText(tester), '0.2000');
      expect(
        textOf(tester, 'financas-transfer-spread').data,
        'Estimated spread: 5.00% (≈ 50.00 BRL, already inside the amounts)',
      );
    });
  });

  testWidgets('a dívida abate o patrimônio e aparece no resumo', (tester) async {
    await tester.runAsync(() async {
      final id = await account('Nubank', 'BRL');
      await add(id, GeneralTransactionType.receita, 5000, '2026-01-02');
      // Principal 1200 sem juros em 12 meses a partir de 2026-01-15: as parcelas
      // vencem de 15/02/2026 a 15/01/2027 e todas as já vencidas abatem.
      await repository.createLiability(
        Liability(
          bankAccountId: id,
          nome: 'Carro',
          titular: 'Eu',
          principal: 1200,
          taxaPercentual: 0,
          prazoMeses: 12,
          sistema: AmortizationSystem.price,
          dataInicio: '2020-01-15',
          createdAt: DateTime(2026, 1, 1),
        ),
      );
    });
    await pumpScreen(tester);

    // 2020 + 12 meses: tudo vencido, saldo devedor zero, nada a mostrar.
    expect(find.byKey(const Key('financas-debt')), findsNothing);
    expect(textOf(tester, 'financas-net-worth').data, 'BRL 3.800,00'); // 5000 - 12 * 100
  });

  testWidgets('dívida em aberto: o resumo mostra o saldo devedor e subtrai do total', (tester) async {
    final start = DateTime.now().add(const Duration(days: 1));
    await tester.runAsync(() async {
      final id = await account('Nubank', 'BRL');
      await add(id, GeneralTransactionType.receita, 5000, '2026-01-02');
      await repository.createLiability(
        Liability(
          bankAccountId: id,
          nome: 'Carro',
          titular: 'Eu',
          principal: 1200,
          taxaPercentual: 0,
          prazoMeses: 12,
          sistema: AmortizationSystem.price,
          dataInicio: toIsoDay(start),
          createdAt: DateTime(2026, 1, 1),
        ),
      );
    });
    await pumpScreen(tester);

    // Nenhuma parcela venceu: a conta segue com 5000 e a dívida inteira abate.
    expect(textOf(tester, 'financas-debt').data, 'Dívidas −BRL 1.200,00');
    expect(textOf(tester, 'financas-net-worth').data, 'BRL 3.800,00');
  });

  testWidgets('tela de dívidas: cadastra, mostra saldo e cronograma, e exclui', (tester) async {
    late BankAccount nubank;
    await tester.runAsync(() async {
      final id = await account('Nubank', 'BRL');
      nubank = BankAccount(
        id: id,
        nome: 'Nubank',
        titular: 'Eu',
        currency: 'BRL',
        createdAt: DateTime(2026, 1, 1),
      );
    });
    await tester.pumpWidget(
      localizedApp(
        FinancasLiabilitiesScreen(accounts: [nubank], now: DateTime(2026, 3, 15)),
      ),
    );
    Future<void> settle(bool Function() ready) async {
      for (var i = 0; i < 200; i++) {
        await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 25)));
        await tester.pump();
        if (ready()) break;
      }
    }

    await settle(() => find.text('Nenhuma dívida cadastrada ainda.').evaluate().isNotEmpty);
    expect(find.text('Nenhuma dívida cadastrada ainda.'), findsOneWidget);

    await tester.tap(find.text('Dívida'));
    await tester.pumpAndSettle();
    await tester.enterText(find.byKey(const Key('financas-liability-name')), 'Carro');
    await tester.enterText(find.byKey(const Key('financas-liability-principal')), '1200');
    await tester.enterText(find.byKey(const Key('financas-liability-rate')), '0');
    await tester.enterText(find.byKey(const Key('financas-liability-term')), '12');
    await tester.tap(find.widgetWithText(FilledButton, 'Cadastrar'));
    await tester.pumpAndSettle();
    await settle(() => find.text('Carro').evaluate().isNotEmpty);

    // Início em 15/03/2026 (o "hoje" injetado): nenhuma parcela venceu ainda.
    final summary = tester.widget<Text>(find.byWidgetPredicate(
      (w) => w is Text && (w.key as ValueKey?)?.value.toString().contains('financas-liability-summary-') == true,
    ));
    expect(summary.data, contains('Saldo devedor BRL 1.200,00'));
    expect(summary.data, contains('0 de 12 parcelas pagas'));
    expect(summary.data, contains('Próxima: BRL 100,00 em 15/04/2026'));

    await tester.tap(find.text('Carro'));
    await tester.pumpAndSettle();
    expect(find.textContaining('01 · 15/04/2026 · BRL 100,00'), findsOneWidget);

    await tester.tap(find.text('Excluir dívida'));
    await tester.pumpAndSettle();
    await tester.tap(find.widgetWithText(FilledButton, 'Excluir'));
    await tester.pumpAndSettle();
    await settle(() => find.text('Nenhuma dívida cadastrada ainda.').evaluate().isNotEmpty);
    expect(find.text('Nenhuma dívida cadastrada ainda.'), findsOneWidget);
  });

  testWidgets('empréstimo marcado soma ao patrimônio; desmarcado fica de fora', (tester) async {
    await tester.runAsync(() async {
      await account('Nubank', 'BRL');
      final who = await repository.insertBorrower(
        Borrower(nome: 'Irmão', createdAt: DateTime(2026, 1, 1)),
      );
      Future<int> lend(double principal, bool include) => repository.createLoan(
        Loan(
          borrowerId: who,
          principal: principal,
          dataInicio: '2026-01-10',
          includeInNetWorth: include,
          currency: 'BRL',
          createdAt: DateTime(2026, 1, 10),
        ),
      );
      await lend(500, true);
      await lend(9000, false);
    });
    await pumpScreen(tester);

    expect(textOf(tester, 'financas-loans').data, 'Empréstimos a receber BRL 500,00');
    expect(textOf(tester, 'financas-net-worth').data, 'BRL 500,00');
  });

  testWidgets('tela de empréstimos: cadastra, baixa, mostra o saldo e exclui', (tester) async {
    await tester.pumpWidget(
      localizedApp(FinancasLoansScreen(accounts: const [], now: DateTime(2026, 3, 15))),
    );
    Future<void> settle(bool Function() ready) async {
      for (var i = 0; i < 200; i++) {
        await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 25)));
        await tester.pump();
        if (ready()) break;
      }
    }

    String summary() => tester
        .widget<Text>(find.byWidgetPredicate(
          (w) => w is Text && (w.key as ValueKey?)?.value.toString().contains('financas-loan-summary-') == true,
        ))
        .data!;

    await settle(() => find.text('Nenhum empréstimo cadastrado ainda.').evaluate().isNotEmpty);
    expect(find.text('Nenhum empréstimo cadastrado ainda.'), findsOneWidget);

    await tester.tap(find.text('Empréstimo'));
    await tester.pumpAndSettle();
    await tester.enterText(find.byKey(const Key('financas-loan-new-borrower')), 'Irmão');
    await tester.enterText(find.byKey(const Key('financas-loan-principal')), '1000');
    await tester.enterText(find.byKey(const Key('financas-loan-rate')), '1');
    await tester.tap(find.widgetWithText(FilledButton, 'Cadastrar'));
    await tester.pumpAndSettle();
    await settle(() => find.text('Irmão').evaluate().isNotEmpty);

    // Início no "hoje" injetado (15/03/2026): nenhum mês completo, sem juros.
    expect(summary(), contains('A receber BRL 1.000,00'));
    expect(summary(), isNot(contains('Juros acumulados')));

    await tester.tap(find.text('Irmão'));
    await tester.pumpAndSettle();
    expect(find.text('Nenhuma baixa ainda.'), findsOneWidget);
    await tester.tap(find.text('Registrar baixa'));
    await tester.pumpAndSettle();
    await tester.enterText(find.byKey(const Key('financas-repay-received')), '300');
    await tester.tap(find.widgetWithText(FilledButton, 'Registrar'));
    await tester.pumpAndSettle();
    await settle(() => find.textContaining('baixou BRL 300,00').evaluate().isNotEmpty);

    expect(summary(), contains('A receber BRL 700,00'));
    expect(find.textContaining('recebido BRL 300,00 · baixou BRL 300,00'), findsOneWidget);

    await tester.tap(find.text('Excluir'));
    await tester.pumpAndSettle();
    await tester.tap(find.widgetWithText(FilledButton, 'Excluir'));
    await tester.pumpAndSettle();
    await settle(() => find.text('Nenhum empréstimo cadastrado ainda.').evaluate().isNotEmpty);
    expect(find.text('Nenhum empréstimo cadastrado ainda.'), findsOneWidget);
  });

  // P37 d2, caracterização: a linha "Recebido a mais/a menos" do resumo (`?loanExtraLine(...)` no
  // `_card`) só aparece com recebido != baixado; o teste acima baixa só com recebido == baixado.
  testWidgets('tela de empréstimos: o resumo diz "recebido a mais" e depois "a menos"', (
    tester,
  ) async {
    await tester.pumpWidget(
      localizedApp(FinancasLoansScreen(accounts: const [], now: DateTime(2026, 3, 15))),
    );
    Future<void> settle(bool Function() ready) async {
      for (var i = 0; i < 200; i++) {
        await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 25)));
        await tester.pump();
        if (ready()) break;
      }
    }

    String summary() => tester
        .widget<Text>(find.byWidgetPredicate(
          (w) => w is Text && (w.key as ValueKey?)?.value.toString().contains('financas-loan-summary-') == true,
        ))
        .data!;

    Future<void> repay(String received, String writtenOff) async {
      await tester.tap(find.text('Registrar baixa'));
      await tester.pumpAndSettle();
      await tester.enterText(find.byKey(const Key('financas-repay-received')), received);
      await tester.enterText(find.byKey(const Key('financas-repay-written-off')), writtenOff);
      await tester.tap(find.widgetWithText(FilledButton, 'Registrar'));
      await tester.pumpAndSettle();
    }

    await settle(() => find.text('Nenhum empréstimo cadastrado ainda.').evaluate().isNotEmpty);
    await tester.tap(find.text('Empréstimo'));
    await tester.pumpAndSettle();
    await tester.enterText(find.byKey(const Key('financas-loan-new-borrower')), 'Irmão');
    await tester.enterText(find.byKey(const Key('financas-loan-principal')), '1000');
    await tester.tap(find.widgetWithText(FilledButton, 'Cadastrar'));
    await tester.pumpAndSettle();
    await settle(() => find.text('Irmão').evaluate().isNotEmpty);
    expect(summary(), contains('A receber BRL 1.000,00'));
    expect(summary(), isNot(contains('Recebido a')), reason: 'sem baixa, sem diferença');

    await tester.tap(find.text('Irmão'));
    await tester.pumpAndSettle();
    // recebeu 300 e baixou 200: 100 a mais
    await repay('300', '200');
    await settle(() => summary().contains('A receber BRL 800,00'));
    expect(summary(), contains('A receber BRL 800,00'));
    expect(summary(), contains('Recebido a mais: BRL 100,00'));

    // recebeu 50 e baixou 300: o acumulado (100 - 250) passa a 150 a menos
    await repay('50', '300');
    await settle(() => summary().contains('A receber BRL 500,00'));
    expect(summary(), contains('A receber BRL 500,00'));
    expect(summary(), contains('Recebido a menos: BRL 150,00'));
    expect(summary(), isNot(contains('Recebido a mais')));
  });

  testWidgets('o botão Categorias abre a tela de categorias', (tester) async {
    await pumpScreen(tester);

    await tester.tap(find.byTooltip('Categorias'));
    for (var i = 0; i < 200; i++) {
      await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 25)));
      await tester.pump();
      if (find.text('Nenhuma categoria cadastrada ainda.').evaluate().isNotEmpty) break;
    }

    expect(find.text('Nenhuma categoria cadastrada ainda.'), findsOneWidget);
  });

  test('textos do aviso: moedas em ordem e plural dos itens fora', () {
    expect(fxUnavailableBanner(pt, {'PYG', 'ARS'}), contains('ARS, PYG'));
    expect(missingItemsNote(pt, 0), isNull);
    expect(missingItemsNote(pt, 1), '1 item fora da soma por falta de câmbio ou cotação.');
    expect(missingItemsNote(pt, 3), '3 itens fora da soma por falta de câmbio ou cotação.');
  });

  test('textos do aviso em inglês', () {
    expect(
      fxUnavailableBanner(en, {'PYG', 'ARS'}),
      'Exchange rate unavailable right now for ARS, PYG. '
      'Items in those currencies are left out of net worth.',
    );
    expect(missingItemsNote(en, 0), isNull);
    expect(missingItemsNote(en, 1), '1 item left out of the sum for lack of exchange rate or quote.');
    expect(missingItemsNote(en, 3), '3 items left out of the sum for lack of exchange rate or quote.');
  });

  // Idioma do aparelho em inglês (ADR 0001).
  group('em inglês', () {
    testWidgets('a aba: título, resumo com ponto decimal, aviso de câmbio e botões', (tester) async {
      late int pyg;
      await tester.runAsync(() async {
        pyg = await account('Banco', 'PYG');
        final brl = await account('Nubank', 'BRL');
        await add(pyg, GeneralTransactionType.receita, 1000000, '2026-01-02');
        await add(brl, GeneralTransactionType.receita, 50, '2026-01-06');
      });
      await pumpScreen(tester, locale: 'en');

      expect(find.text('Finances'), findsOneWidget);
      expect(find.text('Net worth'), findsOneWidget);
      expect(textOf(tester, 'financas-cash').data, 'Cash BRL 50.00');
      expect(textOf(tester, 'financas-portfolio').data, 'Portfolio BRL 0.00');
      expect(textOf(tester, 'financas-missing').data, '1 item left out of the sum for lack of exchange rate or quote.');
      expect(textOf(tester, 'financas-fx-banner').data, fxUnavailableBanner(en, {'PYG'}));
      expect(textOf(tester, 'financas-equivalent-$pyg').data, 'no exchange rate PYG/BRL');
      expect(textOf(tester, 'financas-balance-$pyg').data, 'PYG 1,000,000.00');
      for (final tooltip in ['Transfer', 'Loans', 'Debts', 'Categories', 'Refresh']) {
        expect(find.byTooltip(tooltip), findsOneWidget, reason: tooltip);
      }
      expect(find.widgetWithText(FloatingActionButton, 'Account'), findsOneWidget);
      for (final pt in ['Caixa', 'Carteira', 'Patrimônio', 'Transferir', 'Nenhuma']) {
        expect(find.textContaining(pt), findsNothing, reason: pt);
      }
    });

    testWidgets('sem conta: aviso em inglês', (tester) async {
      await pumpScreen(tester, locale: 'en');
      expect(find.text('No accounts yet.'), findsOneWidget);
    });

    testWidgets('transferir com uma conta só avisa em inglês', (tester) async {
      await tester.runAsync(() => account('Alfa', 'BRL'));
      await pumpScreen(tester, locale: 'en');

      await tester.tap(find.byTooltip('Transfer'));
      await tester.pump();

      expect(find.text('Add two accounts to transfer.'), findsOneWidget);
    });

    testWidgets('moedas diferentes: rótulos e taxa efetiva com ponto decimal', (tester) async {
      await tester.runAsync(() async {
        await account('Alfa', 'BRL');
        await account('Beta', 'USD');
      });
      await pumpScreen(tester, locale: 'en');

      await tester.tap(find.byTooltip('Transfer'));
      await tester.pumpAndSettle();
      expect(find.text('From'), findsOneWidget);
      expect(find.text('To'), findsOneWidget);
      expect(find.text('Sent (BRL)'), findsOneWidget);
      expect(find.text('Received (USD)'), findsOneWidget);
      expect(find.textContaining('Spread and fees already included'), findsOneWidget);
      await tester.enterText(find.byKey(const Key('financas-transfer-out')), '520');
      await tester.enterText(find.byKey(const Key('financas-transfer-in')), '100');
      await tester.pump();

      expect(find.textContaining('Effective rate: 1 BRL = 0.1923 USD'), findsOneWidget);
    });

    testWidgets('transferir sem valores avisa em inglês e não grava', (tester) async {
      await tester.runAsync(() async {
        await account('Alfa', 'BRL');
        await account('Beta', 'BRL');
      });
      await pumpScreen(tester, locale: 'en');

      await tester.tap(find.byTooltip('Transfer'));
      await tester.pumpAndSettle();
      await tester.tap(find.widgetWithText(FilledButton, 'Transfer'));
      await tester.pumpAndSettle();

      expect(find.text('Enter the amounts, greater than zero.'), findsOneWidget);
      final all = await tester.runAsync(repository.listTransactions);
      expect(all, isEmpty);
    });

    testWidgets('nova conta: com teclado em tela pequena o último campo é alcançável', (tester) async {
      await pumpScreen(tester, locale: 'en');
      await tester.tap(find.widgetWithText(FloatingActionButton, 'Account'));
      await tester.pumpAndSettle();

      await expectLastDialogFieldReachable(tester);
    });

    testWidgets('nova conta: diálogo em inglês', (tester) async {
      await pumpScreen(tester, locale: 'en');

      await tester.tap(find.widgetWithText(FloatingActionButton, 'Account'));
      await tester.pumpAndSettle();

      expect(find.text('New account'), findsOneWidget);
      expect(find.text('Name'), findsOneWidget);
      expect(find.text('Holder'), findsOneWidget);
      expect(find.text('Currency'), findsOneWidget);
      expect(find.text('Cancel'), findsOneWidget);
      expect(find.text('Save'), findsOneWidget);
    });

    testWidgets('conta com lançamentos: a moeda aparece travada, com o nome da moeda em inglês', (
      tester,
    ) async {
      await tester.runAsync(() async {
        final id = await account('Nubank', 'BRL');
        await add(id, GeneralTransactionType.receita, 10, '2026-01-02');
      });
      await pumpScreen(tester, locale: 'en');

      await tester.tap(find.byType(PopupMenuButton<String>));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Edit'));
      await waitFor(tester, find.text('Edit account'));

      expect(find.text('Edit account'), findsOneWidget);
      expect(find.text("Can't change on an account that already has transactions."), findsOneWidget);
      expect(find.text('BRL — Brazilian real'), findsOneWidget);
    });

    testWidgets('editar uma conta que sumiu mostra o erro traduzido no SnackBar', (tester) async {
      late int id;
      await tester.runAsync(() async => id = await account('Nubank', 'BRL'));
      await pumpScreen(tester, locale: 'en');

      await tester.tap(find.byType(PopupMenuButton<String>));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Edit'));
      await waitFor(tester, find.text('Edit account'));
      // A conta some do banco com o diálogo aberto: salvar bate em `accountNotFound`.
      await tester.runAsync(() => repository.deleteAccount(id));
      await tester.tap(find.widgetWithText(FilledButton, 'Save'));
      await waitFor(tester, find.text('Account not found'));

      expect(find.text('Account not found'), findsOneWidget);
    });

    testWidgets('excluir conta: confirmação em inglês', (tester) async {
      await tester.runAsync(() async {
        final id = await account('Nubank', 'BRL');
        await add(id, GeneralTransactionType.receita, 10, '2026-01-02');
      });
      await pumpScreen(tester, locale: 'en');

      await tester.tap(find.byType(PopupMenuButton<String>));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Delete'));
      await waitFor(tester, find.text('Delete Nubank?'));

      expect(find.text('Delete Nubank?'), findsOneWidget);
      expect(find.text('The transactions of this account will also be deleted.'), findsOneWidget);
    });
  });

  // A tela de Lançamentos de uma conta, nos dois idiomas.
  group('lançamentos de uma conta', () {
    late int cartao;
    late int mercado;

    Future<void> seedAccount(WidgetTester tester) async {
      final month = toIsoDay(DateTime.now()).substring(0, 7);
      await tester.runAsync(() async {
        cartao = await account('Nubank', 'BRL');
        mercado = await repository.insertCategory(
          GeneralTransactionCategory(nome: 'Mercado', createdAt: DateTime(2026, 1, 1)),
        );
        await add(cartao, GeneralTransactionType.receita, 1000, '2026-01-02');
        await repository.insertTransaction(
          GeneralTransaction(
            bankAccountId: cartao,
            type: GeneralTransactionType.despesa,
            categoryId: mercado,
            valor: 250.5,
            date: '$month-01',
            createdAt: DateTime(2026, 1, 1),
          ),
        );
        await add(cartao, GeneralTransactionType.receita, 99, '2999-01-01'); // futuro
      });
    }

    Future<void> openAccount(WidgetTester tester, String locale) async {
      await seedAccount(tester);
      await pumpScreen(tester, locale: locale);
      await tester.tap(find.text('Nubank'));
      await waitFor(tester, find.byKey(const Key('financas-account-balance')));
      // O saldo aparece antes da lista; espera também os lançamentos carregarem.
      await waitFor(tester, find.byType(Card));
    }

    testWidgets('pt: saldo, tipos, categoria, data e o aviso de lançamento futuro', (tester) async {
      await openAccount(tester, 'pt');

      expect(find.text('Saldo'), findsOneWidget);
      expect(textOf(tester, 'financas-account-balance').data, 'BRL 749,50');
      expect(find.text('Nenhum lançamento nesta conta ainda.'), findsNothing);
      expect(find.textContaining('Despesa · Mercado · '), findsOneWidget);
      expect(find.textContaining('Receita · 02/01/2026'), findsOneWidget);
      expect(find.textContaining('ainda não entra no saldo'), findsOneWidget);
      expect(find.widgetWithText(FloatingActionButton, 'Lançamento'), findsOneWidget);
    });

    testWidgets('en: o mesmo, em inglês e com datas mês/dia/ano', (tester) async {
      await openAccount(tester, 'en');

      expect(find.text('Balance'), findsOneWidget);
      expect(textOf(tester, 'financas-account-balance').data, 'BRL 749.50');
      expect(find.textContaining('Expense · Mercado · '), findsOneWidget); // nome da categoria é dado
      expect(find.textContaining('Income · 01/02/2026'), findsOneWidget);
      expect(find.textContaining('not in the balance yet'), findsOneWidget);
      expect(find.widgetWithText(FloatingActionButton, 'Transaction'), findsOneWidget);
      for (final pt in ['Saldo', 'Receita', 'Despesa', 'ainda não']) {
        expect(find.textContaining(pt), findsNothing, reason: pt);
      }
    });

    testWidgets('novo lançamento: com teclado em tela pequena o último campo é alcançável', (tester) async {
      await openAccount(tester, 'en');
      await tester.tap(find.widgetWithText(FloatingActionButton, 'Transaction'));
      await tester.pumpAndSettle();

      await expectLastDialogFieldReachable(tester);
    });

    testWidgets('novo lançamento: o diálogo cabe numa tela de 360 de largura', (tester) async {
      await openAccount(tester, 'en');
      tester.view.devicePixelRatio = 1;
      tester.view.physicalSize = const Size(360, 800);
      addTearDown(tester.view.reset);
      await tester.pumpAndSettle();
      tester.takeException(); // o que a tela por baixo sobrar não é o assunto

      // Guarda o detalhe do erro (qual `Row` estourou), que o `takeException` não traz.
      final erros = <FlutterErrorDetails>[];
      final anterior = FlutterError.onError;
      FlutterError.onError = erros.add;
      try {
        await tester.tap(find.widgetWithText(FloatingActionButton, 'Transaction'));
        await tester.pumpAndSettle();
      } finally {
        FlutterError.onError = anterior;
      }

      expect(find.text('New transaction'), findsOneWidget);
      expect(find.byKey(const Key('financas-tx-category')), findsOneWidget, reason: 'premissa: há seletor');
      expect(erros.map((e) => e.toString()).toList(), isEmpty);
    });

    testWidgets('en: novo lançamento, validação e exclusão em inglês', (tester) async {
      await openAccount(tester, 'en');

      await tester.tap(find.widgetWithText(FloatingActionButton, 'Transaction'));
      await tester.pumpAndSettle();
      expect(find.text('New transaction'), findsOneWidget);
      expect(find.text('Income'), findsWidgets);
      expect(find.text('Expense'), findsWidgets);
      expect(find.text('Category'), findsOneWidget);
      expect(find.text('Amount (BRL)'), findsOneWidget);
      expect(find.text('Notes'), findsOneWidget);

      await tester.tap(find.widgetWithText(FilledButton, 'Save'));
      await tester.pumpAndSettle();
      expect(find.text('Enter an amount greater than zero.'), findsOneWidget);
    });

    testWidgets('en: confirmar a exclusão diz o tipo, o valor e a data em inglês', (tester) async {
      await openAccount(tester, 'en');

      await tester.tap(find.byIcon(Icons.delete_outline).first);
      await tester.pumpAndSettle();

      expect(find.text('Delete transaction?'), findsOneWidget);
      expect(find.textContaining(' of BRL '), findsWidgets);
      expect(find.textContaining(' on '), findsWidgets);
    });

    testWidgets('sem lançamentos: aviso nos dois idiomas', (tester) async {
      await tester.runAsync(() => account('Vazia', 'BRL'));
      await pumpScreen(tester, locale: 'en');
      await tester.tap(find.text('Vazia'));
      await waitFor(tester, find.text('No transactions in this account yet.'));
      expect(find.text('No transactions in this account yet.'), findsOneWidget);
    });
  });

  // Categorias nos dois idiomas.
  group('categorias em inglês', () {
    testWidgets('lista, limite, gasto do mês e estouro com ponto decimal', (tester) async {
      late int mercado;
      late int cartao;
      final month = toIsoDay(DateTime.now()).substring(0, 7);
      await tester.runAsync(() async {
        cartao = await account('Nubank', 'BRL');
        mercado = await repository.insertCategory(
          GeneralTransactionCategory(nome: 'Mercado', limiteMensal: 500, createdAt: DateTime(2026, 1, 1)),
        );
        await repository.insertTransaction(
          GeneralTransaction(
            bankAccountId: cartao,
            type: GeneralTransactionType.despesa,
            categoryId: mercado,
            valor: 600,
            date: '$month-01',
            createdAt: DateTime(2026, 1, 1),
          ),
        );
      });
      await tester.pumpWidget(
        localizedApp(
          FinancasCategoriesScreen(
            base: 'BRL',
            ratesToBrl: const {},
            accounts: [
              BankAccount(id: cartao, nome: 'Nubank', titular: 'Eu', currency: 'BRL', createdAt: DateTime(2026, 1, 1)),
            ],
          ),
          locale: 'en',
        ),
      );
      for (var i = 0; i < 200; i++) {
        await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 25)));
        await tester.pump();
        if (find.byKey(Key('financas-category-spent-$mercado')).evaluate().isNotEmpty) break;
      }

      expect(find.text('Categories'), findsOneWidget);
      expect(textOf(tester, 'financas-category-spent-$mercado').data, 'BRL 600.00 of BRL 500.00');
      expect(textOf(tester, 'financas-category-over-$mercado').data, 'Over by BRL 100.00');
      expect(find.widgetWithText(FloatingActionButton, 'Category'), findsOneWidget);
    });

    testWidgets('sem categorias, novo diálogo e validação em inglês', (tester) async {
      await tester.pumpWidget(
        localizedApp(
          const FinancasCategoriesScreen(base: 'BRL', ratesToBrl: {}, accounts: []),
          locale: 'en',
        ),
      );
      for (var i = 0; i < 100; i++) {
        await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 25)));
        await tester.pump();
        if (find.text('No categories yet.').evaluate().isNotEmpty) break;
      }
      expect(find.text('No categories yet.'), findsOneWidget);

      await tester.tap(find.widgetWithText(FloatingActionButton, 'Category'));
      await tester.pumpAndSettle();
      expect(find.text('New category'), findsOneWidget);
      expect(find.text('Monthly limit (BRL)'), findsOneWidget);
      expect(find.text('Empty = no limit.'), findsOneWidget);

      await tester.tap(find.widgetWithText(FilledButton, 'Save'));
      await tester.pumpAndSettle();
      expect(find.text('Enter the name and, if any, a limit greater than zero.'), findsOneWidget);
    });

    // P27 + P30 (b): o nome repetido é recusado pelo repositório; o diálogo CONTINUA aberto, com o
    // que a pessoa digitou, e a recusa aparece dentro dele. Sem o `unfocus` antigo: salvar com o
    // campo focado não pode lançar "controller used after being disposed" (P30 a).
    const takenText = 'A category named "Mercado" already exists: choose another name, or rename the other one';

    Future<void> openNewCategoryWithMercado(WidgetTester tester) async {
      await tester.runAsync(() async {
        await repository.insertCategory(
          GeneralTransactionCategory(nome: 'Mercado', limiteMensal: 500, createdAt: DateTime(2026, 1, 1)),
        );
      });
      await tester.pumpWidget(
        localizedApp(
          const FinancasCategoriesScreen(base: 'BRL', ratesToBrl: {}, accounts: []),
          locale: 'en',
        ),
      );
      await waitFor(tester, find.text('Mercado'));
      await tester.tap(find.widgetWithText(FloatingActionButton, 'Category'));
      await tester.pumpAndSettle();
    }

    Future<void> waitDialogGone(WidgetTester tester, {String title = 'New category'}) async {
      for (var i = 0; i < 200; i++) {
        await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 25)));
        await tester.pump(const Duration(milliseconds: 50));
        if (find.text(title).evaluate().isEmpty) break;
      }
      await tester.pumpAndSettle();
    }

    // P30 (3): em tela pequena com o teclado aberto, o diálogo rola; sem isso o campo do limite fica
    // abaixo dos botões, fora do alcance do toque.
    testWidgets('diálogo de categoria com teclado em tela pequena: o limite é alcançável', (tester) async {
      tester.view.devicePixelRatio = 1;
      tester.view.physicalSize = const Size(360, 480);
      addTearDown(tester.view.reset);
      await openNewCategoryWithMercado(tester);

      tester.view.viewInsets = const FakeViewPadding(bottom: 250);
      await tester.pumpAndSettle();

      expect(tester.takeException(), isNull);
      await tester.ensureVisible(find.byType(TextField).last);
      await tester.pumpAndSettle();
      await tester.enterText(find.byType(TextField).last, '777');
      expect(find.widgetWithText(TextField, '777').hitTestable(), findsOneWidget);
    });

    testWidgets('recusa com teclado em tela pequena: a mensagem aparece à vista', (tester) async {
      tester.view.devicePixelRatio = 1;
      tester.view.physicalSize = const Size(360, 480);
      addTearDown(tester.view.reset);
      await openNewCategoryWithMercado(tester);
      tester.view.viewInsets = const FakeViewPadding(bottom: 250);
      await tester.pumpAndSettle();

      await tester.enterText(find.byType(TextField).first, 'Mercado');
      await tester.tap(find.widgetWithText(FilledButton, 'Save'));
      await waitFor(tester, find.byKey(const Key('financas-category-error')));

      expect(find.byKey(const Key('financas-category-error')), findsOneWidget, reason: 'premissa: houve recusa');
      expect(find.byKey(const Key('financas-category-error')).hitTestable(), findsOneWidget);
    });

    testWidgets('nome repetido: o diálogo fica aberto com o digitado e a recusa aparece nele', (tester) async {
      await openNewCategoryWithMercado(tester);
      await tester.enterText(find.byType(TextField).first, 'Mercado');
      await tester.enterText(find.byType(TextField).last, '777');
      await tester.tap(find.widgetWithText(FilledButton, 'Save'));
      await waitFor(tester, find.textContaining('already exists'));

      expect(tester.takeException(), isNull);
      expect(find.text('New category'), findsOneWidget, reason: 'o diálogo não fecha na recusa');
      expect(find.byKey(const Key('financas-category-error')), findsOneWidget);
      expect(find.text(takenText), findsOneWidget);
      expect(find.widgetWithText(TextField, 'Mercado'), findsOneWidget, reason: 'o nome digitado fica');
      expect(find.widgetWithText(TextField, '777'), findsOneWidget, reason: 'o limite digitado fica');
      expect(await tester.runAsync(() => repository.listCategories()), hasLength(1));
    });

    testWidgets('depois da recusa, corrigir o nome e salvar cria a categoria e fecha o diálogo', (tester) async {
      await openNewCategoryWithMercado(tester);
      await tester.enterText(find.byType(TextField).first, 'Mercado');
      await tester.tap(find.widgetWithText(FilledButton, 'Save'));
      await waitFor(tester, find.textContaining('already exists'));
      expect(find.text('New category'), findsOneWidget);

      await tester.enterText(find.byType(TextField).first, 'Lazer');
      await tester.tap(find.widgetWithText(FilledButton, 'Save'));
      await waitDialogGone(tester);

      expect(tester.takeException(), isNull);
      expect(find.text('New category'), findsNothing);
      expect(find.byKey(const Key('financas-category-error')), findsNothing);
      expect(find.text('Lazer'), findsOneWidget, reason: 'a lista mostra a nova');
      final nomes = (await tester.runAsync(() => repository.listCategories()))!.map((c) => c.nome);
      expect(nomes, containsAll(['Mercado', 'Lazer']));
    });

    testWidgets('Cancelar fecha o diálogo mesmo depois de uma recusa e nada é criado', (tester) async {
      await openNewCategoryWithMercado(tester);
      await tester.enterText(find.byType(TextField).first, 'Mercado');
      await tester.tap(find.widgetWithText(FilledButton, 'Save'));
      await waitFor(tester, find.textContaining('already exists'));
      expect(find.text('New category'), findsOneWidget);

      await tester.tap(find.widgetWithText(TextButton, 'Cancel'));
      await tester.pumpAndSettle();

      expect(tester.takeException(), isNull);
      expect(find.text('New category'), findsNothing);
      expect(await tester.runAsync(() => repository.listCategories()), hasLength(1));
    });

    testWidgets('nome em branco: o diálogo fica aberto e a mensagem aparece nele', (tester) async {
      await openNewCategoryWithMercado(tester);
      await tester.tap(find.widgetWithText(FilledButton, 'Save'));
      await tester.pumpAndSettle();

      expect(find.text('New category'), findsOneWidget, reason: 'o diálogo não fecha na recusa');
      expect(find.byKey(const Key('financas-category-error')), findsOneWidget);
      expect(find.text('Enter the name and, if any, a limit greater than zero.'), findsOneWidget);
    });

    testWidgets('salvar com o campo focado cria a categoria sem exceção solta', (tester) async {
      await openNewCategoryWithMercado(tester);
      await tester.enterText(find.byType(TextField).first, 'Novo');
      await tester.tap(find.widgetWithText(FilledButton, 'Save'));
      await waitDialogGone(tester);

      expect(tester.takeException(), isNull);
      expect(find.text('Novo'), findsOneWidget);
      final nomes = (await tester.runAsync(() => repository.listCategories()))!.map((c) => c.nome);
      expect(nomes, containsAll(['Mercado', 'Novo']));
    });

    // I1 da revisão: fechar o diálogo (Cancelar, toque fora, voltar) com a gravação em voo não
    // pode deixar a lista velha. O DB só avança em tempo real dentro do `runAsync`, então tocar
    // Cancelar logo depois de Salvar fecha o diálogo ANTES de a gravação terminar.
    testWidgets('fechar o diálogo com a gravação em voo grava e mostra a categoria na lista', (tester) async {
      await openNewCategoryWithMercado(tester);
      await tester.enterText(find.byType(TextField).first, 'Lazer');
      await tester.tap(find.widgetWithText(FilledButton, 'Save'));
      await tester.tap(find.widgetWithText(TextButton, 'Cancel'));
      await tester.pumpAndSettle();
      expect(find.text('New category'), findsNothing, reason: 'o diálogo fechou antes de a gravação acabar');

      await waitFor(tester, find.text('Lazer'));

      expect(tester.takeException(), isNull);
      expect(find.text('Lazer'), findsOneWidget, reason: 'a lista foi recarregada depois da gravação');
      final nomes = (await tester.runAsync(() => repository.listCategories()))!.map((c) => c.nome);
      expect(nomes, containsAll(['Mercado', 'Lazer']));
    });

    // I-A da 2ª leitura: Cancelar durante a gravação e a gravação terminando ENQUANTO o diálogo
    // ainda anima a saída (relógio avançado só 20 ms): o `_submit` retoma com o `State` ainda
    // montado e não pode dar um 2º `pop` que feche a tela de categorias.
    testWidgets('gravação que termina durante a animação de saída do diálogo não fecha a tela', (tester) async {
      await openNewCategoryWithMercado(tester);
      await tester.enterText(find.byType(TextField).first, 'Lazer');
      await tester.tap(find.widgetWithText(FilledButton, 'Save'));
      await tester.tap(find.widgetWithText(TextButton, 'Cancel'));
      await tester.pump(const Duration(milliseconds: 20));
      await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 300)));
      await tester.pump(const Duration(milliseconds: 20));
      await tester.pumpAndSettle();

      expect(tester.takeException(), isNull);
      expect(find.text('Categories'), findsOneWidget, reason: 'a tela de categorias continua aberta');
      await waitFor(tester, find.text('Lazer'));
      expect(find.text('Lazer'), findsOneWidget);
    });

    // I4 da revisão: a edição de uma categoria existente pelo diálogo.
    Future<void> openEditMercado(WidgetTester tester) async {
      await tester.tap(find.byType(PopupMenuButton<String>));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Edit'));
      await tester.pumpAndSettle();
    }

    testWidgets('editar: esvaziar o limite e salvar tira o limite da categoria e fecha o diálogo', (tester) async {
      await tester.runAsync(() async {
        await repository.insertCategory(
          GeneralTransactionCategory(nome: 'Mercado', limiteMensal: 500, createdAt: DateTime(2026, 1, 1)),
        );
      });
      await tester.pumpWidget(
        localizedApp(
          const FinancasCategoriesScreen(base: 'BRL', ratesToBrl: {}, accounts: []),
          locale: 'en',
        ),
      );
      await waitFor(tester, find.text('Mercado'));
      await openEditMercado(tester);
      expect(find.text('Edit category'), findsOneWidget);
      await tester.enterText(find.byType(TextField).last, '');
      await tester.tap(find.widgetWithText(FilledButton, 'Save'));
      await waitDialogGone(tester, title: 'Edit category');

      expect(tester.takeException(), isNull);
      expect(find.text('Edit category'), findsNothing, reason: 'o diálogo fechou depois de gravar');
      final lista = (await tester.runAsync(() => repository.listCategories()))!;
      expect(lista, hasLength(1));
      expect(lista.single.nome, 'Mercado');
      expect(lista.single.limiteMensal, isNull);
    });

    testWidgets('editar: renomear para um nome que outra categoria já usa é recusado dentro do diálogo', (tester) async {
      await tester.runAsync(() async {
        for (final nome in ['Mercado', 'Lazer']) {
          await repository.insertCategory(
            GeneralTransactionCategory(nome: nome, limiteMensal: 500, createdAt: DateTime(2026, 1, 1)),
          );
        }
      });
      await tester.pumpWidget(
        localizedApp(
          const FinancasCategoriesScreen(base: 'BRL', ratesToBrl: {}, accounts: []),
          locale: 'en',
        ),
      );
      await waitFor(tester, find.text('Mercado'));
      // a ordem da lista não é a do insert: edita a categoria 'Mercado' pelo menu da linha dela
      await tester.tap(find.descendant(
        of: find.ancestor(of: find.text('Mercado'), matching: find.byType(Card)),
        matching: find.byType(PopupMenuButton<String>),
      ));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Edit'));
      await tester.pumpAndSettle();
      await tester.enterText(find.byType(TextField).first, 'Lazer');
      await tester.tap(find.widgetWithText(FilledButton, 'Save'));
      await waitFor(tester, find.textContaining('already exists'));

      expect(find.text('Edit category'), findsOneWidget, reason: 'o diálogo não fecha na recusa');
      expect(find.byKey(const Key('financas-category-error')), findsOneWidget);
      final nomes = (await tester.runAsync(() => repository.listCategories()))!.map((c) => c.nome);
      expect(nomes, unorderedEquals(['Mercado', 'Lazer']));
    });

    // O limite preenchido na edição segue o separador do idioma (antes: `toString()`, ponto).
    for (final (locale, expected) in [('pt', '1500,5'), ('en', '1500.5')]) {
      testWidgets('edição preenche o limite com o separador do idioma ($locale)', (tester) async {
        await tester.runAsync(() async {
          await repository.insertCategory(
            GeneralTransactionCategory(nome: 'Mercado', limiteMensal: 1500.5, createdAt: DateTime(2026, 1, 1)),
          );
        });
        await tester.pumpWidget(
          localizedApp(
            const FinancasCategoriesScreen(base: 'BRL', ratesToBrl: {}, accounts: []),
            locale: locale,
          ),
        );
        await waitFor(tester, find.text('Mercado'));

        await tester.tap(find.byType(PopupMenuButton<String>));
        await tester.pumpAndSettle();
        await tester.tap(find.text(locale == 'pt' ? 'Editar' : 'Edit'));
        await tester.pumpAndSettle();

        expect(find.widgetWithText(TextField, expected), findsOneWidget);
      });
    }
  });

  // Dívidas e Empréstimos nos dois idiomas (ADR 0001, PR 3b).
  group('dívidas e empréstimos em inglês', () {
    testWidgets('dívida: cadastra, resumo, cronograma e sistema de amortização em inglês', (tester) async {
      late BankAccount nubank;
      await tester.runAsync(() async {
        final id = await account('Nubank', 'BRL');
        nubank = BankAccount(id: id, nome: 'Nubank', titular: 'Eu', currency: 'BRL', createdAt: DateTime(2026, 1, 1));
      });
      await tester.pumpWidget(
        localizedApp(
          FinancasLiabilitiesScreen(accounts: [nubank], now: DateTime(2026, 3, 15)),
          locale: 'en',
        ),
      );
      await waitFor(tester, find.text('No debts yet.'));
      expect(find.text('Debts'), findsOneWidget);

      await tester.tap(find.widgetWithText(FloatingActionButton, 'Debt'));
      await tester.pumpAndSettle();
      expect(find.text('New debt'), findsOneWidget);
      expect(find.text('Price (fixed installment)'), findsOneWidget);
      expect(find.text('Installment 1 is due one month after the start.'), findsOneWidget);
      expect(find.text('Start 03/15/2026'), findsOneWidget);
      await tester.enterText(find.byKey(const Key('financas-liability-name')), 'Car');
      await tester.enterText(find.byKey(const Key('financas-liability-principal')), '1200');
      await tester.enterText(find.byKey(const Key('financas-liability-rate')), '0');
      await tester.enterText(find.byKey(const Key('financas-liability-term')), '12');
      await tester.tap(find.widgetWithText(FilledButton, 'Add'));
      await waitFor(tester, find.textContaining('Outstanding balance'));

      final summary = tester.widget<Text>(find.byWidgetPredicate(
        (w) => w is Text && (w.key as ValueKey?)?.value.toString().contains('financas-liability-summary-') == true,
      ));
      expect(summary.data, contains('Outstanding balance BRL 1,200.00'));
      expect(summary.data, contains('0 of 12 installments paid'));
      expect(summary.data, contains('Next: BRL 100.00 on 04/15/2026'));

      await tester.tap(find.text('Car'));
      await tester.pumpAndSettle();
      expect(find.text('Price (fixed installment) · 0.0% per month · principal BRL 1,200.00'), findsOneWidget);
      expect(find.textContaining('01 · 04/15/2026 · BRL 100.00 (interest BRL 0.00)'), findsOneWidget);

      await tester.tap(find.text('Delete debt'));
      await tester.pumpAndSettle();
      expect(find.text('Delete Car?'), findsOneWidget);
      expect(find.text("This debt's installments are also removed from the account's transactions."), findsOneWidget);
      await tester.tap(find.widgetWithText(FilledButton, 'Delete'));
      await waitFor(tester, find.text('No debts yet.'));
      expect(find.text('No debts yet.'), findsOneWidget);
    });

    testWidgets('dívida sem conta: avisa em inglês', (tester) async {
      await tester.pumpWidget(
        localizedApp(FinancasLiabilitiesScreen(accounts: const [], now: DateTime(2026, 3, 15)), locale: 'en'),
      );
      await waitFor(tester, find.text('No debts yet.'));

      await tester.tap(find.widgetWithText(FloatingActionButton, 'Debt'));
      await tester.pumpAndSettle();

      expect(find.text('Add an account before the debt.'), findsOneWidget);
    });

    testWidgets('empréstimo: cadastra, baixa, taxa negativa recusada e exclui, tudo em inglês', (tester) async {
      await tester.pumpWidget(
        localizedApp(FinancasLoansScreen(accounts: const [], now: DateTime(2026, 3, 15)), locale: 'en'),
      );
      await waitFor(tester, find.text('No loans yet.'));
      expect(find.text('Loans'), findsOneWidget);

      await tester.tap(find.widgetWithText(FloatingActionButton, 'Loan'));
      await tester.pumpAndSettle();
      expect(find.text('New loan'), findsOneWidget);
      expect(find.text('Without an account it is just a record: no balance changes.'), findsOneWidget);
      await tester.enterText(find.byKey(const Key('financas-loan-new-borrower')), 'Brother');
      await tester.enterText(find.byKey(const Key('financas-loan-principal')), '1000');
      await tester.tap(find.widgetWithText(FilledButton, 'Add'));
      // Não esperar por 'Brother': o texto digitado no diálogo também casa com `find.text`.
      await waitFor(tester, find.textContaining('To receive'));

      String summary() => tester
          .widget<Text>(find.byWidgetPredicate(
            (w) => w is Text && (w.key as ValueKey?)?.value.toString().contains('financas-loan-summary-') == true,
          ))
          .data!;
      expect(summary(), contains('To receive BRL 1,000.00'));
      expect(summary(), contains('Principal BRL 1,000.00 on 03/15/2026'));

      await tester.tap(find.text('Brother'));
      await tester.pumpAndSettle();
      expect(find.text('No repayments yet.'), findsOneWidget);

      await tester.tap(find.text('Register repayment'));
      await tester.pumpAndSettle();
      await tester.enterText(find.byKey(const Key('financas-repay-received')), '300');
      await tester.tap(find.widgetWithText(FilledButton, 'Register'));
      await waitFor(tester, find.textContaining('written off BRL 300.00'));
      expect(summary(), contains('To receive BRL 700.00'));
      expect(find.text('03/15/2026 · received BRL 300.00 · written off BRL 300.00'), findsOneWidget);

      await tester.tap(find.text('Edit'));
      await tester.pumpAndSettle();
      expect(find.text('Edit loan'), findsOneWidget);
      await tester.enterText(find.byKey(const Key('financas-loan-edit-rate')), '-1');
      await tester.tap(find.widgetWithText(FilledButton, 'Save'));
      await tester.pumpAndSettle();
      expect(find.text('The rate cannot be negative.'), findsOneWidget);

      await tester.tap(find.text('Delete'));
      await tester.pumpAndSettle();
      expect(find.text('Delete the loan to Brother?'), findsOneWidget);
      await tester.tap(find.widgetWithText(FilledButton, 'Delete'));
      await waitFor(tester, find.text('No loans yet.'));
      expect(find.text('No loans yet.'), findsOneWidget);
    });

    testWidgets('empréstimo inválido: aviso em inglês e nada é gravado', (tester) async {
      await tester.pumpWidget(
        localizedApp(FinancasLoansScreen(accounts: const [], now: DateTime(2026, 3, 15)), locale: 'en'),
      );
      await waitFor(tester, find.text('No loans yet.'));

      await tester.tap(find.widgetWithText(FloatingActionButton, 'Loan'));
      await tester.pumpAndSettle();
      await tester.tap(find.widgetWithText(FilledButton, 'Add'));
      await tester.pumpAndSettle();

      expect(
        find.text('Enter the borrower and a principal greater than zero; the rate, if any, cannot be negative.'),
        findsOneWidget,
      );
      expect(find.text('No loans yet.'), findsOneWidget);
    });
  });

  // A frase do lançamento gerado vem do vínculo, no idioma da tela (o banco guarda `notes` nulo).
  group('lançamentos gerados na lista da conta', () {
    for (final (locale, installment, granted) in [
      ('pt', 'Carro — parcela 2/2', 'Empréstimo para Irmão'),
      ('en', 'Carro — installment 2/2', 'Loan to Irmão'),
    ]) {
      testWidgets('frase derivada em $locale; observação própria continua valendo', (tester) async {
        late BankAccount nubank;
        await tester.runAsync(() async {
          final id = await account('Nubank', 'BRL');
          nubank = BankAccount(id: id, nome: 'Nubank', titular: 'Eu', currency: 'BRL', createdAt: DateTime(2026, 1, 1));
          await repository.createLiability(
            Liability(
              bankAccountId: id,
              nome: 'Carro',
              titular: 'Eu',
              principal: 200,
              taxaPercentual: 0,
              prazoMeses: 2,
              sistema: AmortizationSystem.price,
              dataInicio: '2026-01-15',
              createdAt: DateTime(2026, 1, 1),
            ),
          );
          final who = await repository.insertBorrower(Borrower(nome: 'Irmão', createdAt: DateTime(2026, 1, 1)));
          await repository.createLoan(
            Loan(
              borrowerId: who,
              bankAccountId: id,
              principal: 50,
              dataInicio: '2026-01-10',
              includeInNetWorth: true,
              currency: 'BRL',
              createdAt: DateTime(2026, 1, 10),
            ),
          );
          await repository.insertTransaction(
            GeneralTransaction(
              bankAccountId: id,
              type: GeneralTransactionType.despesa,
              valor: 10,
              date: '2026-01-11',
              notes: 'Reserva',
              createdAt: DateTime(2026, 1, 11),
            ),
          );
        });
        await tester.pumpWidget(localizedApp(FinancasTransactionsScreen(account: nubank), locale: locale));
        await waitFor(tester, find.textContaining(installment));

        expect(find.textContaining(installment), findsOneWidget);
        expect(find.textContaining(granted), findsOneWidget);
        expect(find.textContaining('Reserva'), findsOneWidget);
      });
    }
  });

  // ADR 0008, lado do celular: só a linha da perna de saída oferece "Editar custos"; o diálogo
  // abre com os custos que a transferência já tem e o salvar troca o conjunto inteiro.
  group('editar os custos de uma transferência na lista da conta', () {
    BankAccount named(int id, String nome) =>
        BankAccount(id: id, nome: nome, titular: 'Eu', currency: 'BRL', createdAt: DateTime(2026, 1, 1));

    testWidgets('a perna de saída abre os custos e o salvar os troca; a de entrada não tem o gesto', (tester) async {
      late BankAccount alfa;
      late BankAccount beta;
      late int transferId;
      await tester.runAsync(() async {
        final a = await account('Alfa', 'BRL');
        final b = await account('Beta', 'BRL');
        alfa = named(a, 'Alfa');
        beta = named(b, 'Beta');
        transferId = await repository.createTransfer(
          fromAccountId: a,
          toAccountId: b,
          valorSaida: 100,
          valorEntrada: 100,
          date: '2026-01-05',
          // A tarifa vem primeiro (id menor, índice 0 no diálogo) e há dois IOF: o tipo de cada
          // custo precisa vir da categoria gravada, nem "sempre IOF" nem "sempre tarifa" serve.
          costs: [
            const TransferCost(TransferCostKind.fee, 7),
            const TransferCost(TransferCostKind.iof, 1.95),
            const TransferCost(TransferCostKind.iof, 3.1),
          ],
        );
      });

      await tester.pumpWidget(localizedApp(FinancasTransactionsScreen(key: const ValueKey('beta'), account: beta)));
      await waitFor(tester, find.byKey(const Key('financas-account-balance')));
      expect(find.byTooltip('Editar custos'), findsNothing);

      await tester.pumpWidget(localizedApp(FinancasTransactionsScreen(key: const ValueKey('alfa'), account: alfa)));
      await waitFor(tester, find.byKey(const Key('financas-account-balance')));
      expect(find.byTooltip('Editar custos'), findsOneWidget);

      await tester.tap(find.byTooltip('Editar custos'));
      await tester.pumpAndSettle();
      String fieldText(String key) => tester.widget<TextField>(find.byKey(Key(key))).controller!.text;
      expect(fieldText('financas-edit-cost-valor-0'), '7');
      expect(fieldText('financas-edit-cost-valor-1'), '1,95');
      expect(fieldText('financas-edit-cost-valor-2'), '3,1');
      DropdownButton<TransferCostKind> kindOf(int i) =>
          tester.widget(find.byKey(Key('financas-edit-cost-kind-$i')));
      expect([for (var i = 0; i < 3; i++) kindOf(i).value], [
        TransferCostKind.fee,
        TransferCostKind.iof,
        TransferCostKind.iof,
      ]);

      // Troca a tarifa, remove o primeiro IOF e troca o segundo (que passa a ser o índice 1).
      await tester.enterText(find.byKey(const Key('financas-edit-cost-valor-0')), '8,5');
      await tester.tap(find.byKey(const Key('financas-edit-cost-remove-1')));
      await tester.pump();
      await tester.enterText(find.byKey(const Key('financas-edit-cost-valor-1')), '2,4');
      await tester.tap(find.widgetWithText(FilledButton, 'Salvar'));
      await tester.pumpAndSettle();

      late List<GeneralTransaction> costs;
      for (var i = 0; i < 200; i++) {
        costs = (await tester.runAsync(() => repository.listTransactions()))!
            .where((t) => t.transferId == transferId && t.type == GeneralTransactionType.despesa)
            .toList();
        if (costs.length == 2 && costs.any((t) => t.valor == 2.4) && costs.any((t) => t.valor == 8.5)) break;
        await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 25)));
        await tester.pump();
      }
      final names = {for (final c in (await tester.runAsync(() => repository.listCategories()))!) c.id: c.nome};

      // O valor identifica o custo; a categoria gravada diz o tipo que a tela mandou.
      expect({for (final t in costs) t.valor: names[t.categoryId]}, {8.5: 'Fees', 2.4: 'Taxes'}, reason: '$costs');
      expect(costs, hasLength(2));
    });

    testWidgets('transferência sem custo: o lápis abre o diálogo vazio, sem frase de recusa', (tester) async {
      late BankAccount alfa;
      await tester.runAsync(() async {
        final a = await account('Alfa', 'BRL');
        final b = await account('Beta', 'BRL');
        alfa = named(a, 'Alfa');
        await repository.createTransfer(
          fromAccountId: a,
          toAccountId: b,
          valorSaida: 100,
          valorEntrada: 100,
          date: '2026-01-05',
        );
      });

      await tester.pumpWidget(localizedApp(FinancasTransactionsScreen(key: const ValueKey('alfa'), account: alfa)));
      await waitFor(tester, find.byKey(const Key('financas-account-balance')));
      await tester.tap(find.byTooltip('Editar custos'));
      await tester.pumpAndSettle();

      expect(find.byKey(const Key('financas-edit-cost-add')), findsOneWidget);
      expect(find.byKey(const Key('financas-edit-cost-valor-0')), findsNothing);
      expect(find.textContaining('não está na categoria Taxes nem Fees'), findsNothing);
    });

    // A frase pt de `finErrTransferCostNotRecognized`, por extenso: é o que o usuário lê.
    const refusal =
        'Um custo desta transferência não está na categoria Taxes nem Fees (ela pode ter sido renomeada ou apagada), '
        'então os custos não podem ser editados. Se a categoria foi renomeada, renomeie-a de volta para Taxes ou Fees. '
        'Se foi apagada, apague a transferência e crie de novo.';

    testWidgets('custo em categoria renomeada: o lápis mostra a frase sem abrir o diálogo; com a tela desatualizada o salvar recusa; renomeada de volta, salva', (
      tester,
    ) async {
      late BankAccount alfa;
      late int transferId;
      await tester.runAsync(() async {
        final a = await account('Alfa', 'BRL');
        final b = await account('Beta', 'BRL');
        alfa = named(a, 'Alfa');
        transferId = await repository.createTransfer(
          fromAccountId: a,
          toAccountId: b,
          valorSaida: 100,
          valorEntrada: 100,
          date: '2026-01-05',
          costs: [const TransferCost(TransferCostKind.iof, 1.95)],
        );
      });

      Future<void> openDialog(String key) async {
        await tester.pumpWidget(localizedApp(FinancasTransactionsScreen(key: ValueKey(key), account: alfa)));
        await waitFor(tester, find.byKey(const Key('financas-account-balance')));
        await tester.tap(find.byTooltip('Editar custos'));
        await tester.pumpAndSettle();
      }

      Future<void> pumpUntil(Future<bool> Function() done) async {
        for (var i = 0; i < 200; i++) {
          if ((await tester.runAsync(done)) ?? false) return;
          await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 25)));
          await tester.pump(const Duration(milliseconds: 100));
        }
        fail('a condição não ficou verdadeira');
      }

      Future<List<GeneralTransaction>> costRows() async => (await repository.listTransactions())
          .where((t) => t.transferId == transferId && t.type == GeneralTransactionType.despesa)
          .toList();

      Future<List<Map<String, Object?>>> allRows() async =>
          (await repository.listTransactions()).map((t) => t.toMap()).toList();

      // Só existe uma categoria (a Taxes que o `createTransfer` criou para o IOF).
      Future<void> renameOnlyCategory(String nome) async {
        final only = (await repository.listCategories()).single;
        await repository.updateCategory(
          GeneralTransactionCategory(id: only.id, nome: nome, createdAt: only.createdAt),
        );
      }

      Future<void> saveWith(String valor) async {
        await tester.enterText(find.byKey(const Key('financas-edit-cost-valor-0')), valor);
        await tester.pump();
        await tester.tap(find.widgetWithText(FilledButton, 'Salvar'));
        await tester.pumpAndSettle();
      }

      // Uma edição válida primeiro: sem ela a recusa podia ser só "o diálogo não grava nada".
      await openDialog('valida');
      await saveWith('2,4');
      await pumpUntil(() async => (await costRows()).single.valor == 2.4);

      // Camada de baixo (o repositório): a tela foi carregada com a categoria ainda em Taxes e ela
      // é renomeada depois (por outra tela), então a checagem da tela não vê e o diálogo abre; só o
      // salvar recusa.
      await tester.pumpWidget(localizedApp(FinancasTransactionsScreen(key: const ValueKey('antiga'), account: alfa)));
      await waitFor(tester, find.byKey(const Key('financas-account-balance')));
      await tester.runAsync(() => renameOnlyCategory('Imposto'));
      final beforeStale = (await tester.runAsync(allRows))!;
      await tester.tap(find.byTooltip('Editar custos'));
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('financas-edit-cost-valor-0')), findsOneWidget);
      await saveWith('9,9');
      await pumpUntil(() async => find.text(refusal).evaluate().isNotEmpty);
      expect(find.text(refusal), findsOneWidget);
      expect((await tester.runAsync(allRows))!, beforeStale);
      // Tira a SnackBar à mão (esperar o tempo dela não a removeu no CI): sem isso a frase do passo
      // seguinte seria a desta, e o teste de "recusa sem abrir o diálogo" passaria pela frase velha.
      ScaffoldMessenger.of(tester.element(find.byType(Scaffold).first)).clearSnackBars();
      await tester.pumpAndSettle();
      expect(find.text(refusal), findsNothing);

      // Camada de cima (a tela): com a lista recém-carregada, o lápis já recusa, sem abrir o
      // diálogo e sem tocar no banco.
      final before = (await tester.runAsync(allRows))!;
      await openDialog('recusa');
      expect(find.text(refusal), findsOneWidget);
      expect(find.byKey(const Key('financas-edit-cost-valor-0')), findsNothing);
      expect((await tester.runAsync(allRows))!, before);
      ScaffoldMessenger.of(tester.element(find.byType(Scaffold).first)).clearSnackBars();
      await tester.pumpAndSettle();

      // A saída que a frase oferece: com a categoria de volta em Taxes, o mesmo salvar passa.
      await tester.runAsync(() => renameOnlyCategory('Taxes'));
      await openDialog('volta');
      await saveWith('9,9');
      await pumpUntil(() async => (await costRows()).single.valor == 9.9);
    });

    // Duas formas de a categoria deixar de ser reconhecida, cada uma com a tela recém-aberta: só a
    // checagem da tela recusa aqui (o diálogo nem abre).
    Future<void> expectRefusedWithoutDialog(WidgetTester tester, BankAccount alfa) async {
      await tester.pumpWidget(localizedApp(FinancasTransactionsScreen(key: const ValueKey('recusa'), account: alfa)));
      await waitFor(tester, find.byKey(const Key('financas-account-balance')));
      await tester.tap(find.byTooltip('Editar custos'));
      await tester.pumpAndSettle();
      expect(find.text(refusal), findsOneWidget);
      expect(find.byKey(const Key('financas-edit-cost-valor-0')), findsNothing);
    }

    testWidgets('só um dos custos fora de Taxes e Fees já basta para o lápis recusar', (tester) async {
      late BankAccount alfa;
      await tester.runAsync(() async {
        final a = await account('Alfa', 'BRL');
        final b = await account('Beta', 'BRL');
        alfa = named(a, 'Alfa');
        await repository.createTransfer(
          fromAccountId: a,
          toAccountId: b,
          valorSaida: 100,
          valorEntrada: 100,
          date: '2026-01-05',
          // Um custo em Fees (id menor, primeiro) e outro em Taxes: só o 2º fica sem categoria válida.
          costs: [const TransferCost(TransferCostKind.fee, 7), const TransferCost(TransferCostKind.iof, 1.95)],
        );
        final taxes = (await repository.listCategories()).singleWhere((c) => c.nome == 'Taxes');
        await repository.updateCategory(
          GeneralTransactionCategory(id: taxes.id, nome: 'Imposto', createdAt: taxes.createdAt),
        );
      });

      await expectRefusedWithoutDialog(tester, alfa);
    });

    testWidgets('custo cuja categoria foi apagada (fica sem categoria) também recusa antes de abrir', (tester) async {
      late BankAccount alfa;
      await tester.runAsync(() async {
        final a = await account('Alfa', 'BRL');
        final b = await account('Beta', 'BRL');
        alfa = named(a, 'Alfa');
        await repository.createTransfer(
          fromAccountId: a,
          toAccountId: b,
          valorSaida: 100,
          valorEntrada: 100,
          date: '2026-01-05',
          costs: [const TransferCost(TransferCostKind.iof, 1.95)],
        );
        final taxes = (await repository.listCategories()).singleWhere((c) => c.nome == 'Taxes');
        await repository.deleteCategory(taxes.id!);
        // Premissa: o custo ficou sem categoria, não só com a categoria escondida.
        final cost = (await repository.listTransactions()).singleWhere((t) => t.type == GeneralTransactionType.despesa);
        expect(cost.categoryId, isNull);
      });

      await expectRefusedWithoutDialog(tester, alfa);
    });
  });

  // P25 (e): `deleteTransaction` apaga TODAS as linhas com o mesmo `transfer_id` (as duas pernas e
  // todos os custos), inclusive quando quem se apaga é uma linha de custo. O diálogo de apagar tem de
  // dizer isso, caso a caso; o texto vem do prompt da tarefa (literais, não dos getters).
  group('apagar um lançamento de transferência na lista da conta', () {
    BankAccount named(int id, String nome) =>
        BankAccount(id: id, nome: nome, titular: 'Eu', currency: 'BRL', createdAt: DateTime(2026, 1, 1));

    const legPt = 'A outra perna e os custos desta transferência também serão apagados.';
    const legEn = 'The other leg and the costs of this transfer will also be deleted.';
    const costPt = 'Apagar um custo apaga a transferência inteira: as duas pernas e todos os custos.';

    late BankAccount alfa;
    late BankAccount beta;
    late int transferId;

    // Uma transferência Alfa -> Beta com dois custos (tarifa e IOF): quatro linhas com o mesmo
    // `transfer_id`, três delas na conta de origem.
    Future<void> seedTransfer(WidgetTester tester) async {
      await tester.runAsync(() async {
        final a = await account('Alfa', 'BRL');
        final b = await account('Beta', 'BRL');
        alfa = named(a, 'Alfa');
        beta = named(b, 'Beta');
        transferId = await repository.createTransfer(
          fromAccountId: a,
          toAccountId: b,
          valorSaida: 100,
          valorEntrada: 100,
          date: '2026-01-05',
          costs: [const TransferCost(TransferCostKind.fee, 7), const TransferCost(TransferCostKind.iof, 1.95)],
        );
      });
    }

    Future<List<GeneralTransaction>> transferRows() async =>
        (await repository.listTransactions()).where((t) => t.id == transferId || t.transferId == transferId).toList();

    // O cartão da lista que mostra o tipo [typeName] (o tipo está no subtítulo do cartão).
    Finder tileOfType(String typeName) =>
        find.ancestor(of: find.textContaining(typeName), matching: find.byType(ListTile)).first;

    // Abre a tela da conta e o diálogo de apagar da linha de [tile]; confere que o diálogo abriu.
    Future<void> openDeleteDialog(
      WidgetTester tester,
      BankAccount screenAccount,
      Finder Function() tile,
      AppLocalizations l,
      String locale,
    ) async {
      await tester.pumpWidget(localizedApp(FinancasTransactionsScreen(account: screenAccount), locale: locale));
      await waitFor(tester, find.byKey(const Key('financas-account-balance')));
      await tester.tap(find.descendant(of: tile(), matching: find.byIcon(Icons.delete_outline)));
      await tester.pumpAndSettle();
      expect(find.text(l.txDeleteTitle), findsOneWidget, reason: 'o diálogo de apagar não abriu');
    }

    // Confirma o diálogo e espera o SQLite (fora do relógio falso) terminar de apagar a transferência.
    Future<List<GeneralTransaction>> confirmAndWaitGone(WidgetTester tester, String confirmLabel) async {
      await tester.tap(find.widgetWithText(FilledButton, confirmLabel));
      await tester.pumpAndSettle();
      var left = (await tester.runAsync(transferRows))!;
      for (var i = 0; i < 200 && left.isNotEmpty; i++) {
        await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 25)));
        await tester.pump();
        left = (await tester.runAsync(transferRows))!;
      }
      return left;
    }

    testWidgets('apagar a perna de saída: o diálogo avisa da outra perna e dos custos, e tudo some', (tester) async {
      await seedTransfer(tester);
      // Premissa: as quatro linhas existem e a perna de saída está na lista de Alfa.
      expect((await tester.runAsync(transferRows))!, hasLength(4));

      await openDeleteDialog(tester, alfa, () => tileOfType('Transferência (saída)'), pt, 'pt');
      expect(find.textContaining(legPt), findsOneWidget);
      expect(find.textContaining('Apagar um custo apaga a transferência inteira'), findsNothing);

      final left = await confirmAndWaitGone(tester, 'Excluir');
      expect(left, isEmpty, reason: '$left');
    });

    testWidgets('apagar a perna de entrada: o diálogo avisa da outra perna e dos custos, e tudo some', (tester) async {
      await seedTransfer(tester);
      expect((await tester.runAsync(transferRows))!, hasLength(4));

      await openDeleteDialog(tester, beta, () => tileOfType('Transferência (entrada)'), pt, 'pt');
      expect(find.textContaining(legPt), findsOneWidget);
      expect(find.textContaining('Apagar um custo apaga a transferência inteira'), findsNothing);

      final left = await confirmAndWaitGone(tester, 'Excluir');
      expect(left, isEmpty, reason: '$left');
    });

    // Apagar um custo apagaria a transferência inteira (`deleteTransaction` apaga pelo
    // `transfer_id`); por isso a linha de custo não tem o botão. Os custos se mexem pelo lápis da
    // perna de saída. O controle é a perna de saída, que mantém o apagar e o lápis.
    testWidgets('a linha de custo não tem botão de apagar; a perna de saída continua com apagar e lápis', (tester) async {
      await seedTransfer(tester);
      expect((await tester.runAsync(transferRows))!, hasLength(4));

      await tester.pumpWidget(localizedApp(FinancasTransactionsScreen(account: alfa), locale: 'pt'));
      await waitFor(tester, find.byKey(const Key('financas-account-balance')));
      final costTiles = find.ancestor(of: find.textContaining('Despesa'), matching: find.byType(ListTile));
      expect(costTiles, findsNWidgets(2), reason: 'a tarifa e o IOF têm de estar na lista');
      expect(find.descendant(of: costTiles, matching: find.byIcon(Icons.delete_outline)), findsNothing);

      final legTile = tileOfType('Transferência (saída)');
      expect(find.descendant(of: legTile, matching: find.byIcon(Icons.delete_outline)), findsOneWidget);
      expect(find.descendant(of: legTile, matching: find.byIcon(Icons.edit_outlined)), findsOneWidget);
    });

    testWidgets('apagar um lançamento sem transferência: o diálogo não traz nenhum dos dois avisos', (tester) async {
      late BankAccount solo;
      await tester.runAsync(() async {
        final a = await account('Alfa', 'BRL');
        solo = named(a, 'Alfa');
        await add(a, GeneralTransactionType.despesa, 12, '2026-01-05');
        // Premissa: a linha existe e não pertence a nenhuma transferência.
        final rows = await repository.listTransactions();
        expect(rows, hasLength(1));
        expect(rows.single.transferId, isNull);
      });

      await openDeleteDialog(tester, solo, () => tileOfType('Despesa'), pt, 'pt');
      expect(find.textContaining('Despesa de'), findsOneWidget, reason: 'o corpo do diálogo não apareceu');
      expect(find.textContaining('transferência'), findsNothing);
      expect(find.textContaining(legPt), findsNothing);
      expect(find.textContaining(costPt), findsNothing);
    });

    testWidgets('em inglês, a perna de saída traz o aviso da outra perna e dos custos', (tester) async {
      await seedTransfer(tester);
      expect((await tester.runAsync(transferRows))!, hasLength(4));

      await openDeleteDialog(tester, alfa, () => tileOfType('Transfer (out)'), en, 'en');
      expect(find.textContaining(legEn), findsOneWidget);
      expect(find.textContaining('Deleting a cost deletes the whole transfer'), findsNothing);
    });

    testWidgets('em inglês, a linha de custo também não tem o botão de apagar', (tester) async {
      await seedTransfer(tester);
      expect((await tester.runAsync(transferRows))!, hasLength(4));

      await tester.pumpWidget(localizedApp(FinancasTransactionsScreen(account: alfa), locale: 'en'));
      await waitFor(tester, find.byKey(const Key('financas-account-balance')));
      final costTiles = find.ancestor(of: find.textContaining('Expense'), matching: find.byType(ListTile));
      expect(costTiles, findsNWidgets(2), reason: 'a tarifa e o IOF têm de estar na lista');
      expect(find.descendant(of: costTiles, matching: find.byIcon(Icons.delete_outline)), findsNothing);
    });

    // Caracterização (passa de primeira; só a mutação `transferId == null` trocada por "é de
    // transferência" a prova). Perna de saída legada, sem `transfer_id`, por SQL cru (estado que o
    // app não produz): não há outra linha para apagar junto, então nenhum aviso, e só ela some.
    testWidgets('apagar a perna de saída sem transfer_id: nenhum aviso, e some só aquela linha', (tester) async {
      late BankAccount solo;
      late int legId;
      late int otherId;
      await tester.runAsync(() async {
        final a = await account('Alfa', 'BRL');
        solo = named(a, 'Alfa');
        final db = await AppDatabase.instance();
        legId = await db.insert('general_transactions', {
          'bank_account_id': a,
          'transaction_type': GeneralTransactionType.transferenciaSaida.value,
          'valor': 100.0,
          'transaction_date': '2026-01-05',
          'created_at': DateTime(2026, 1, 5).toIso8601String(),
        });
        await add(a, GeneralTransactionType.despesa, 12, '2026-01-05');
        // Premissa: a perna existe sem `transfer_id` e há outra linha, que não pode sumir.
        final rows = await repository.listTransactions();
        expect(rows, hasLength(2));
        final leg = rows.singleWhere((t) => t.id == legId);
        expect(leg.type, GeneralTransactionType.transferenciaSaida);
        expect(leg.transferId, isNull);
        otherId = rows.singleWhere((t) => t.id != legId).id!;
      });

      await openDeleteDialog(tester, solo, () => tileOfType('Transferência (saída)'), pt, 'pt');
      expect(find.textContaining(legPt), findsNothing);
      expect(find.textContaining(costPt), findsNothing);

      await tester.tap(find.widgetWithText(FilledButton, 'Excluir'));
      await tester.pumpAndSettle();
      var ids = <int?>[legId];
      for (var i = 0; i < 200 && ids.contains(legId); i++) {
        await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 25)));
        await tester.pump();
        ids = (await tester.runAsync(() => repository.listTransactions()))!.map((t) => t.id).toList();
      }
      expect(ids, [otherId]);
    });
  });

  // P25 (f) e (c): testes de CARACTERIZAÇÃO, sobre código que já existe (passam de primeira; só as
  // mutações os provam).
  group('editar os custos: caminhos de erro da tela (caracterização)', () {
    BankAccount named(int id, String nome) =>
        BankAccount(id: id, nome: nome, titular: 'Eu', currency: 'BRL', createdAt: DateTime(2026, 1, 1));

    Future<void> openCostDialog(WidgetTester tester, BankAccount screenAccount) async {
      await tester.pumpWidget(localizedApp(FinancasTransactionsScreen(account: screenAccount)));
      await waitFor(tester, find.byKey(const Key('financas-account-balance')));
      await tester.tap(find.byTooltip('Editar custos'));
      await tester.pumpAndSettle();
    }

    // Espera, fora do relógio falso, a SnackBar do erro aparecer.
    Future<void> waitForSnackBar(WidgetTester tester) async {
      for (var i = 0; i < 200 && find.byType(SnackBar).evaluate().isEmpty; i++) {
        await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 25)));
        await tester.pump(const Duration(milliseconds: 50));
      }
      await tester.pump();
    }

    // (f) `_editCosts` captura `on Object`: uma exceção que NÃO é FinanceArgumentError nem
    // FinanceStateError também vira SnackBar. O banco falha de verdade: a tabela dos lançamentos é
    // derrubada depois de a tela carregar e antes de o salvar, então o `updateTransferCosts` real
    // lança `DatabaseException` (no such table). Limite: que o SQLite desfaz a escrita quando ela
    // falha no meio fica NÃO PROVADO aqui, porque a falha vem na primeira leitura da transação, antes
    // de qualquer escrita.
    testWidgets('erro que não é de Finanças no salvar vira SnackBar, o diálogo fecha e a tela continua', (tester) async {
      late BankAccount alfa;
      await tester.runAsync(() async {
        final a = await account('Alfa', 'BRL');
        final b = await account('Beta', 'BRL');
        alfa = named(a, 'Alfa');
        await repository.createTransfer(
          fromAccountId: a,
          toAccountId: b,
          valorSaida: 100,
          valorEntrada: 100,
          date: '2026-01-05',
          costs: [const TransferCost(TransferCostKind.iof, 1.95)],
        );
      });

      await openCostDialog(tester, alfa);
      // Premissa: o diálogo abriu com o custo que a transferência tem.
      expect(find.byKey(const Key('financas-edit-cost-valor-0')), findsOneWidget);
      await tester.runAsync(() async {
        final db = await AppDatabase.instance();
        await db.execute('DROP TABLE general_transactions');
      });

      await tester.enterText(find.byKey(const Key('financas-edit-cost-valor-0')), '2,4');
      await tester.pump();
      await tester.tap(find.widgetWithText(FilledButton, 'Salvar'));
      await tester.pumpAndSettle();
      await waitForSnackBar(tester);

      // (1) A SnackBar mostra a mensagem da própria exceção (o nome da tabela que sumiu), e não a
      // frase de uma recusa de Finanças.
      final snack = find.byType(SnackBar);
      expect(snack, findsOneWidget);
      expect(find.descendant(of: snack, matching: find.textContaining('general_transactions')), findsOneWidget);
      expect(find.descendant(of: snack, matching: find.textContaining('Taxes nem Fees')), findsNothing);
      // (2) O diálogo fechou e a tela continua montada.
      expect(find.byKey(const Key('financas-edit-cost-valor-0')), findsNothing);
      expect(find.byType(AlertDialog), findsNothing);
      expect(find.byType(FinancasTransactionsScreen), findsOneWidget);
      // (3) Nenhuma exceção ficou sem tratamento.
      expect(tester.takeException(), isNull);
    });

    // (c) Uma perna de saída sem `transfer_id`: estado que o app não produz (SQL cru); não se sabe se
    // existe em dado real: o `transfer_id` entrou junto com as transferências (v18) e `createTransfer`
    // sempre o grava. A lista oferece o lápis por ser `transferenciaSaida`, mas o repositório só
    // aceita `id = transfer_id`. A linha vai por SQL cru: `insertTransaction` só aceita tipos
    // manuais.
    testWidgets('perna de saída sem transfer_id: o lápis aparece e o salvar responde "transferência não encontrada"', (
      tester,
    ) async {
      late BankAccount alfa;
      late int legId;
      await tester.runAsync(() async {
        final a = await account('Alfa', 'BRL');
        alfa = named(a, 'Alfa');
        final db = await AppDatabase.instance();
        legId = await db.insert('general_transactions', {
          'bank_account_id': a,
          'transaction_type': GeneralTransactionType.transferenciaSaida.value,
          'valor': 100.0,
          'transaction_date': '2026-01-05',
          'created_at': DateTime(2026, 1, 5).toIso8601String(),
        });
        // Premissa: a linha existe, é a perna de saída e não tem `transfer_id`.
        final leg = (await repository.listTransactions()).single;
        expect(leg.id, legId);
        expect(leg.type, GeneralTransactionType.transferenciaSaida);
        expect(leg.transferId, isNull);
      });

      await tester.pumpWidget(localizedApp(FinancasTransactionsScreen(account: alfa)));
      await waitFor(tester, find.byKey(const Key('financas-account-balance')));
      // Premissa: o lápis aparece nessa linha legada.
      expect(find.byKey(Key('financas-tx-edit-costs-$legId')), findsOneWidget);

      await tester.tap(find.byTooltip('Editar custos'));
      await tester.pumpAndSettle();
      // O diálogo abre (a linha não tem custos, então a checagem da tela não recusa) e deixa
      // acrescentar um custo.
      expect(find.byKey(const Key('financas-edit-cost-add')), findsOneWidget);
      await tester.tap(find.byKey(const Key('financas-edit-cost-add')));
      await tester.pump();
      await tester.enterText(find.byKey(const Key('financas-edit-cost-valor-0')), '2,4');
      await tester.pump();
      await tester.tap(find.widgetWithText(FilledButton, 'Salvar'));
      await tester.pumpAndSettle();
      await waitForSnackBar(tester);

      expect(find.text(pt.finErrTransferNotFound), findsOneWidget);
      // Nada foi gravado: continua só a perna legada.
      final rows = (await tester.runAsync(() => repository.listTransactions()))!;
      expect(rows.map((t) => t.id), [legId]);
    });
  });
}
