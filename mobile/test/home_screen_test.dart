import 'dart:io';

import 'package:material_ui/material_ui.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:sqflite/sqflite.dart';

import 'package:anchor_mobile/data/db.dart';
import 'package:anchor_mobile/domain/fx_history.dart';
import 'package:anchor_mobile/domain/home_layout.dart';
import 'package:anchor_mobile/domain/money_format.dart';
import 'package:anchor_mobile/domain/profitability.dart';
import 'package:anchor_mobile/domain/profitability_error.dart';
import 'package:anchor_mobile/models/asset.dart';
import 'package:anchor_mobile/models/bank_account.dart';
import 'package:anchor_mobile/models/general_transaction.dart';
import 'package:anchor_mobile/models/position.dart';
import 'package:anchor_mobile/screens/home_screen.dart';
import 'package:anchor_mobile/services/general_finance_repository.dart';
import 'package:anchor_mobile/services/home_layout_repository.dart';
import 'package:anchor_mobile/services/live_positions.dart';

import 'support/localized_app.dart';

// A Home montada de verdade (SQLite ffi, sem rede, cotações injetadas).
void main() {
  final layoutRepository = HomeLayoutRepository();
  late Directory dir;

  setUp(() async {
    dir = await Directory.systemTemp.createTemp('anchor-home-screen-');
    await databaseFactory.setDatabasesPath(dir.path);
    await AppDatabase.resetForTest();
  });

  tearDown(() async {
    await AppDatabase.resetForTest();
    await dir.delete(recursive: true);
  });

  LivePositionRow row(
    String ticker, {
    String currency = 'BRL',
    required double quantity,
    required double avg,
    required double price,
  }) => LivePositionRow(
    Position(
      asset: Asset(
        id: 1,
        ticker: ticker,
        name: ticker,
        assetClass: currency == 'BRL'
            ? AssetClass.acaoBr
            : AssetClass.acaoInternacional,
        currency: currency,
        createdAt: DateTime(2026, 1, 1),
      ),
      netQuantity: quantity,
      averageBuyPrice: avg,
    ),
    price,
  );

  // PETR4: R$ 250 (custo 200). AAPL: US$ 24 = R$ 120 (custo US$ 20 = R$ 100).
  final positions = [
    row('PETR4', quantity: 10, avg: 20, price: 25),
    row('AAPL', currency: 'USD', quantity: 2, avg: 10, price: 12),
  ];

  Future<void> seedCash() async {
    final repository = GeneralFinanceRepository();
    final id = await repository.insertAccount(
      BankAccount(
        nome: 'Nubank',
        titular: 'Eu',
        currency: 'BRL',
        createdAt: DateTime(2026, 1, 1),
      ),
    );
    await repository.insertTransaction(
      GeneralTransaction(
        bankAccountId: id,
        type: GeneralTransactionType.receita,
        valor: 1000,
        date: '2026-01-02',
        createdAt: DateTime(2026, 1, 1),
      ),
    );
  }

  // O SQLite ffi responde em tempo real, fora do relógio falso do teste: sonda
  // até a condição valer em vez de esperar um tempo fixo.
  Future<void> settleUntil(WidgetTester tester, bool Function() ready) async {
    for (var i = 0; i < 200; i++) {
      await tester.runAsync(
        () => Future<void>.delayed(const Duration(milliseconds: 25)),
      );
      await tester.pump();
      if (ready()) break;
    }
    await tester.pump(const Duration(milliseconds: 300));
  }

  bool has(String key) => find.byKey(Key(key)).evaluate().isNotEmpty;

  // Idioma fixado em pt: as asserções são o texto que o app já mostrava (ADR 0001).
  Future<void> pumpHome(
    WidgetTester tester, {
    Future<List<LivePositionRow>> Function()? loadPositions,
    Future<ProfitabilityResult> Function()? loadProfitability,
    String locale = 'pt',
  }) async {
    await tester.pumpWidget(const SizedBox());
    await tester.pumpWidget(
      localizedApp(
        HomeScreen(
          fetchFx: (currency) async =>
              FxHistory([(DateTime.now(), currency == 'USD' ? 5.0 : 1.0)]),
          loadPositions: loadPositions ?? () async => positions,
          loadProfitability: loadProfitability,
        ),
        locale: locale,
      ),
    );
    await settleUntil(tester, () => has('home-net-worth-text'));
  }

  String text(WidgetTester tester, String key) =>
      tester.widget<Text>(find.byKey(Key(key))).data!;

  Future<void> openCustomize(WidgetTester tester) async {
    await tester.tap(find.byKey(const Key('home-customize')));
    await tester.pumpAndSettle();
  }

  Future<void> save(WidgetTester tester) async {
    await tester.tap(find.byKey(const Key('home-save')));
    // a gravação é SQLite real, fora do relógio falso
    await settleUntil(tester, () => !has('home-save'));
  }

  testWidgets('mostra os 5 cards com os valores convertidos para a moeda base', (
    tester,
  ) async {
    await tester.runAsync(seedCash);
    await pumpHome(tester);

    for (final key in HomeWidgetKey.values) {
      expect(has('home-card-${key.id}'), isTrue, reason: key.id);
    }
    expect(text(tester, 'home-total-value-text'), formatMoney(370, 'BRL', locale: 'pt'));
    expect(
      text(tester, 'home-profit-text'),
      homeProfitPercentLabel(70 / 300 * 100, locale: 'pt'),
    );
    expect(
      text(tester, 'home-profit-amount'),
      homeProfitAmountLabel(70, 'BRL', locale: 'pt'),
    );
    // 70 / 300 = 23,333…%: a vírgula decimal é nova no Início em pt (antes saía "23.3%").
    expect(text(tester, 'home-profit-text'), '+23,3%');
    // caixa 1000 + carteira 370
    expect(text(tester, 'home-net-worth-text'), formatMoney(1370, 'BRL', locale: 'pt'));
    expect(has('home-allocation-row-acao_br'), isTrue);
    expect(has('home-allocation-row-acao_internacional'), isTrue);
  });

  testWidgets('sem cotação a carteira não vira prejuízo: o card avisa o que ficou fora', (
    tester,
  ) async {
    await tester.runAsync(seedCash);
    await pumpHome(
      tester,
      loadPositions: () async => [
        row('PETR4', quantity: 10, avg: 20, price: 25),
        LivePositionRow(
          Position(
            asset: Asset(
              id: 2,
              ticker: 'VALE3',
              name: 'VALE3',
              assetClass: AssetClass.acaoBr,
              currency: 'BRL',
              createdAt: DateTime(2026, 1, 1),
            ),
            netQuantity: 100,
            averageBuyPrice: 50,
          ),
          null,
        ),
      ],
    );

    expect(text(tester, 'home-total-value-text'), formatMoney(250, 'BRL', locale: 'pt'));
    expect(
      text(tester, 'home-profit-text'),
      homeProfitPercentLabel(25, locale: 'pt'),
      reason: 'o custo da VALE3 sem cotação não entra',
    );
    expect(
      text(tester, 'home-profit-amount'),
      homeProfitAmountLabel(50, 'BRL', locale: 'pt'),
    );
    expect(has('home-profit-excluded'), isTrue);
    expect(has('home-total-value-missing'), isTrue);
  });

  testWidgets('falha ao cotar não derruba a tela: mostra o erro e mantém os cards', (
    tester,
  ) async {
    await tester.pumpWidget(const SizedBox());
    await tester.pumpWidget(
      localizedApp(
        HomeScreen(
          fetchFx: (_) async => throw StateError('sem rede'),
          loadPositions: () async => throw StateError('sem rede'),
        ),
      ),
    );
    await settleUntil(tester, () => has('home-error'));

    expect(has('home-error'), isTrue);
    expect(has('home-card-total_value'), isTrue);
  });

  // `n` meses com o acumulado (em pontos percentuais) dado por `cumulative(i)`.
  ProfitabilityResult twrResult(int n, double Function(int i) cumulative) =>
      ProfitabilityResult(
        months: [
          for (var i = 0; i < n; i++)
            MonthlyReturn(
              yearMonth: '2025-${(i + 1).toString().padLeft(2, '0')}',
              bmv: 100,
              emv: 100,
              cfTotal: 0,
              rMonthPct: 0,
              rCumulativePct: cumulative(i),
            ),
        ],
        excluded: const [],
      );

  group('card de rentabilidade (TWR)', () {
    // Acumulado: 10% no mês 0 e 34,2% no mês 12 → 12M = 1,342 / 1,10 − 1 = 22,0%.
    testWidgets('com 13 meses ou mais: 12M é o número grande e o acumulado vai embaixo', (
      tester,
    ) async {
      await pumpHome(
        tester,
        loadProfitability: () async =>
            twrResult(13, (i) => i == 0 ? 10 : (i == 12 ? 34.2 : 20)),
      );
      await settleUntil(tester, () => has('home-twr-text'));

      expect(text(tester, 'home-twr-text'), '+22,0%');
      expect(text(tester, 'home-twr-cumulative'), 'Acumulado: +34,2%');
    });

    testWidgets('com menos de 13 meses: o acumulado vira o número grande e o 12M some', (
      tester,
    ) async {
      await pumpHome(
        tester,
        loadProfitability: () async => twrResult(5, (i) => i * 2.0),
      );
      await settleUntil(tester, () => has('home-twr-text'));

      expect(text(tester, 'home-twr-text'), '+8,0%');
      expect(has('home-twr-cumulative'), isFalse);
    });

    testWidgets('sem nenhum mês medido: traço', (tester) async {
      await pumpHome(
        tester,
        loadProfitability: () async =>
            const ProfitabilityResult(months: [], excluded: []),
      );
      await settleUntil(tester, () => has('home-twr-text'));

      expect(text(tester, 'home-twr-text'), '—');
      expect(has('home-twr-cumulative'), isFalse);
    });

    testWidgets('a rentabilidade falhar vira traço e os outros 4 cards seguem normais', (
      tester,
    ) async {
      await tester.runAsync(seedCash);
      await pumpHome(
        tester,
        loadProfitability: () async => throw ProfitabilityError(
          ProfitabilityErrorCode.missingFx,
          {'currency': 'USD'},
        ),
      );
      await settleUntil(tester, () => has('home-twr-text'));

      expect(text(tester, 'home-twr-text'), '—');
      expect(has('home-error'), isFalse);
      expect(text(tester, 'home-total-value-text'), formatMoney(370, 'BRL', locale: 'pt'));
      expect(text(tester, 'home-net-worth-text'), formatMoney(1370, 'BRL', locale: 'pt'));
    });
  });

  // P37 d1: a cor do estilo passado ao Text (com `copyWith(color: null)` ela é a do estilo base:
  // `headlineSmall` no número grande, `bodyMedium` no valor embaixo).
  Color? textColor(WidgetTester tester, String key) =>
      tester.widget<Text>(find.byKey(Key(key))).style?.color;
  ColorScheme schemeOf(WidgetTester tester, String key) =>
      Theme.of(tester.element(find.byKey(Key(key)))).colorScheme;
  Color? bigBase(WidgetTester tester, String key) =>
      Theme.of(tester.element(find.byKey(Key(key)))).textTheme.headlineSmall?.color;
  Color? smallBase(WidgetTester tester, String key) =>
      Theme.of(tester.element(find.byKey(Key(key)))).textTheme.bodyMedium?.color;

  group('P37 d1: cor e texto com valor não finito', () {
    // Custo médio 1e308 × 10 = Infinity: lucro -Infinity e percentual NaN, com o valor finito.
    testWidgets('card de lucro não finito: "—" no percentual e nem verde nem vermelho', (
      tester,
    ) async {
      await pumpHome(
        tester,
        loadPositions: () async => [row('PETR4', quantity: 10, avg: 1e308, price: 25)],
      );

      final scheme = schemeOf(tester, 'home-profit-text');
      expect(text(tester, 'home-profit-text'), '—');
      expect(text(tester, 'home-profit-amount'), 'BRL —');
      expect(textColor(tester, 'home-profit-text'), isNot(scheme.primary));
      expect(textColor(tester, 'home-profit-text'), isNot(scheme.error));
      expect(textColor(tester, 'home-profit-amount'), isNot(scheme.primary));
      expect(textColor(tester, 'home-profit-amount'), isNot(scheme.error));
      // e é exatamente a cor do estilo base (nenhuma terceira cor)
      expect(textColor(tester, 'home-profit-text'), bigBase(tester, 'home-profit-text'));
      expect(textColor(tester, 'home-profit-amount'), smallBase(tester, 'home-profit-amount'));
    });

    testWidgets('card de lucro finito: perda vermelha e ganho verde', (tester) async {
      await pumpHome(
        tester,
        loadPositions: () async => [row('PETR4', quantity: 10, avg: 20, price: 5)],
      );
      final scheme = schemeOf(tester, 'home-profit-text');
      expect(text(tester, 'home-profit-text'), '-75,0%');
      expect(textColor(tester, 'home-profit-text'), scheme.error);
      expect(textColor(tester, 'home-profit-amount'), scheme.error);

      await pumpHome(tester);
      expect(textColor(tester, 'home-profit-text'), scheme.primary);
      expect(textColor(tester, 'home-profit-amount'), scheme.primary);
    });

    // Acumulado de -100% no mês 0 zera a base do 12M (end / 0): +50 dá Infinity, -100 dá NaN.
    for (final (nome, fim, acumulado) in [
      ('Infinity', 50.0, 'Acumulado: +50,0%'),
      ('NaN', -100.0, 'Acumulado: -100,0%'),
    ]) {
      testWidgets('card TWR com 12M $nome: "—" e nem verde nem vermelho', (tester) async {
        await pumpHome(
          tester,
          loadProfitability: () async =>
              twrResult(13, (i) => i == 0 ? -100 : (i == 12 ? fim : 0)),
        );
        await settleUntil(tester, () => has('home-twr-text'));

        final scheme = schemeOf(tester, 'home-twr-text');
        // premissa: é o card grande (com o acumulado), não o "—" sem estilo de "sem mês medido"
        expect(text(tester, 'home-twr-cumulative'), acumulado);
        expect(text(tester, 'home-twr-text'), '—');
        expect(textColor(tester, 'home-twr-text'), isNot(scheme.primary));
        expect(textColor(tester, 'home-twr-text'), isNot(scheme.error));
        expect(textColor(tester, 'home-twr-text'), bigBase(tester, 'home-twr-text'));
      });
    }

    testWidgets('card TWR finito: ganho verde e perda vermelha', (tester) async {
      await pumpHome(tester, loadProfitability: () async => twrResult(5, (i) => i * 2.0));
      await settleUntil(tester, () => has('home-twr-text'));
      final scheme = schemeOf(tester, 'home-twr-text');
      expect(textColor(tester, 'home-twr-text'), scheme.primary);

      await pumpHome(tester, loadProfitability: () async => twrResult(5, (i) => -i * 2.0));
      await settleUntil(tester, () => has('home-twr-text'));
      expect(text(tester, 'home-twr-text'), '-8,0%');
      expect(textColor(tester, 'home-twr-text'), scheme.error);
    });
  });

  // P37 g: lucro +Infinity e TWR -Infinity só tinham teste unitário (os rótulos); aqui a tela inteira.
  // Caracterização: o código já trata (d1), então estes testes passam de primeira e a prova são as mutações.
  group('P37 g: +Infinity e -Infinity na tela', () {
    // PETR4 R$ 1e308 + AAPL US$ 3e307 x 5 = R$ 1,5e308: cada classe é finita (a alocação não lança), a soma
    // passa de 1,797e308 e dá Infinity. Custo R$ 1 + US$ 1 x 5 = R$ 6: lucro +Infinity e percentual +Infinity.
    testWidgets('card de lucro +Infinity: "—" nos dois textos e nem verde nem vermelho', (tester) async {
      await pumpHome(
        tester,
        loadPositions: () async => [
          row('PETR4', quantity: 1, avg: 1, price: 1e308),
          row('AAPL', currency: 'USD', quantity: 1, avg: 1, price: 3e307),
        ],
      );

      final scheme = schemeOf(tester, 'home-profit-text');
      expect(tester.takeException(), isNull);
      // premissa: o total é não finito (o 'BRL —' não distingue +Infinity de -Infinity ou NaN; o sinal
      // vem da conta acima e só as mutações de cor o provam)
      expect(text(tester, 'home-total-value-text'), 'BRL —');
      expect(text(tester, 'home-profit-text'), '—');
      expect(text(tester, 'home-profit-amount'), 'BRL —');
      expect(textColor(tester, 'home-profit-text'), isNot(scheme.primary));
      expect(textColor(tester, 'home-profit-text'), isNot(scheme.error));
      expect(textColor(tester, 'home-profit-amount'), isNot(scheme.primary));
      expect(textColor(tester, 'home-profit-amount'), isNot(scheme.error));
      expect(textColor(tester, 'home-profit-text'), bigBase(tester, 'home-profit-text'));
      expect(textColor(tester, 'home-profit-amount'), smallBase(tester, 'home-profit-amount'));
    });

    // 12M: o acumulado do mês 0 é -100% (base 0) e o do mês 12 é -200% (fim -1): -1 / 0 = -Infinity.
    // O acumulado -200% é injetado: se o cálculo real chega a ele não foi verificado.
    testWidgets('card TWR com 12M -Infinity: "—", acumulado finito e nem verde nem vermelho', (tester) async {
      await pumpHome(
        tester,
        loadProfitability: () async => twrResult(13, (i) => i == 0 ? -100 : (i == 12 ? -200 : 0)),
      );
      await settleUntil(tester, () => has('home-twr-text'));

      final scheme = schemeOf(tester, 'home-twr-text');
      // premissa: é o card grande (com o acumulado)
      expect(text(tester, 'home-twr-cumulative'), 'Acumulado: -200,0%');
      expect(text(tester, 'home-twr-text'), '—');
      expect(textColor(tester, 'home-twr-text'), isNot(scheme.primary));
      expect(textColor(tester, 'home-twr-text'), isNot(scheme.error));
      expect(textColor(tester, 'home-twr-text'), bigBase(tester, 'home-twr-text'));
    });

    // Menos de 13 meses: o acumulado vira o número grande, e o 12M e a linha do acumulado somem.
    for (final (nome, valor) in [('+Infinity', double.infinity), ('-Infinity', double.negativeInfinity)]) {
      testWidgets('card TWR com acumulado $nome (menos de 13 meses): "—" e nem verde nem vermelho', (
        tester,
      ) async {
        await pumpHome(
          tester,
          loadProfitability: () async => twrResult(5, (i) => i == 4 ? valor : 0),
        );
        await settleUntil(tester, () => has('home-twr-text'));

        final scheme = schemeOf(tester, 'home-twr-text');
        expect(has('home-twr-cumulative'), isFalse); // premissa: sem 12M, o acumulado é o grande
        // premissa: é o card grande (com estilo), não o "—" sem estilo de "sem mês medido", que tem a mesma chave
        expect(tester.widget<Text>(find.byKey(const Key('home-twr-text'))).style, isNotNull);
        expect(bigBase(tester, 'home-twr-text'), isNotNull);
        expect(text(tester, 'home-twr-text'), '—');
        expect(textColor(tester, 'home-twr-text'), isNot(scheme.primary));
        expect(textColor(tester, 'home-twr-text'), isNot(scheme.error));
        expect(textColor(tester, 'home-twr-text'), bigBase(tester, 'home-twr-text'));
      });
    }
  });

  testWidgets('esconder um widget e salvar persiste depois de recarregar a tela', (
    tester,
  ) async {
    await pumpHome(tester);

    await openCustomize(tester);
    await tester.tap(find.byKey(const Key('home-visible-profit')));
    await tester.pump();
    await save(tester);

    expect(has('home-card-profit'), isFalse);
    expect(has('home-card-total_value'), isTrue);

    await pumpHome(tester);
    expect(has('home-card-profit'), isFalse, reason: 'recarregou do banco');
    final saved = await tester.runAsync(layoutRepository.load);
    expect(saved!.firstWhere((c) => c.key == HomeWidgetKey.profit).visible, isFalse);
  });

  testWidgets('trocar a largura persiste', (tester) async {
    await pumpHome(tester);

    await openCustomize(tester);
    await tester.tap(find.byKey(const Key('home-wide-total_value')));
    await tester.pump();
    await save(tester);

    final saved = await tester.runAsync(layoutRepository.load);
    expect(
      saved!.firstWhere((c) => c.key == HomeWidgetKey.totalValue).wide,
      isTrue,
    );
  });

  testWidgets('arrastar pela alça reordena e a ordem fica salva', (tester) async {
    await pumpHome(tester);

    await openCustomize(tester);
    await tester.drag(
      find.byKey(const Key('home-handle-total_value')),
      const Offset(0, 200),
    );
    await tester.pumpAndSettle();
    await save(tester);

    final saved = await tester.runAsync(layoutRepository.load);
    final order = [for (final c in saved!) c.key];
    expect(order.first, isNot(HomeWidgetKey.totalValue));
    expect(order.indexOf(HomeWidgetKey.totalValue), greaterThan(0));
    expect(order.toSet(), HomeWidgetKey.values.toSet(), reason: 'nada se perde');
  });

  testWidgets('cancelar descarta o rascunho', (tester) async {
    await pumpHome(tester);

    await openCustomize(tester);
    await tester.tap(find.byKey(const Key('home-visible-profit')));
    await tester.pump();
    await tester.tap(find.byKey(const Key('home-cancel')));
    await tester.pumpAndSettle();

    expect(has('home-card-profit'), isTrue);
    final saved = await tester.runAsync(layoutRepository.load);
    expect(saved!.every((c) => c.visible), isTrue);
  });

  testWidgets('restaurar padrão desfaz a personalização', (tester) async {
    await pumpHome(tester);

    await openCustomize(tester);
    await tester.tap(find.byKey(const Key('home-visible-profit')));
    await tester.pump();
    await save(tester);
    expect(has('home-card-profit'), isFalse);

    await openCustomize(tester);
    await tester.tap(find.byKey(const Key('home-reset')));
    await tester.pump();
    await save(tester);

    expect(has('home-card-profit'), isTrue);
    final saved = await tester.runAsync(layoutRepository.load);
    expect(
      [for (final c in saved!) c.key],
      [for (final c in defaultHomeLayout()) c.key],
    );
  });

  // Idioma do aparelho em inglês (ADR 0001).
  group('em inglês', () {
    testWidgets('cards, valores com ponto decimal e classes de ativo traduzidos', (tester) async {
      await tester.runAsync(seedCash);
      await pumpHome(tester, locale: 'en');

      expect(find.text('Home'), findsOneWidget);
      expect(find.text('Total value'), findsOneWidget);
      expect(find.text('Unrealized profit'), findsOneWidget);
      expect(find.text('Allocation by class'), findsOneWidget);
      expect(find.text('Net worth'), findsOneWidget);
      expect(text(tester, 'home-total-value-text'), formatMoney(370, 'BRL', locale: 'en'));
      expect(text(tester, 'home-total-value-text'), 'BRL 370.00');
      expect(text(tester, 'home-profit-text'), '+23.3%');
      expect(text(tester, 'home-profit-amount'), '+BRL 70.00');
      expect(text(tester, 'home-net-worth-text'), 'BRL 1,370.00');
      expect(find.text('BR stock'), findsOneWidget);
      expect(find.text('International stock'), findsOneWidget);
      expect(find.text('Cash'), findsOneWidget);
      expect(find.text('Portfolio'), findsOneWidget);
      for (final pt in ['Início', 'Valor total', 'Caixa', 'Carteira', 'Ação BR']) {
        expect(find.textContaining(pt), findsNothing, reason: pt);
      }
    });

    testWidgets('erro de cotação e estados vazios em inglês', (tester) async {
      await tester.pumpWidget(const SizedBox());
      await tester.pumpWidget(
        localizedApp(
          HomeScreen(
            fetchFx: (_) async => throw StateError('no network'),
            loadPositions: () async => throw StateError('no network'),
          ),
          locale: 'en',
        ),
      );
      await settleUntil(tester, () => has('home-error'));

      expect(find.textContaining("Couldn't load the quotes right now. Pull to refresh."), findsOneWidget);
    });

    testWidgets('modo Personalizar: título, botões e largura em inglês', (tester) async {
      await pumpHome(tester, locale: 'en');
      await openCustomize(tester);

      expect(find.text('Customize Home'), findsOneWidget);
      expect(find.text('Cancel'), findsOneWidget);
      expect(find.text('Save'), findsOneWidget);
      expect(find.text('Restore default'), findsOneWidget);
      expect(find.text('Half'), findsWidgets);
      expect(find.text('Full'), findsWidgets);
      // Nome do card no editor, no idioma da tela.
      expect(find.text('Net worth'), findsOneWidget);
    });

    testWidgets('sem posições abertas e todos os cards escondidos', (tester) async {
      await pumpHome(tester, locale: 'en', loadPositions: () async => []);
      expect(find.text('No open positions.'), findsOneWidget);

      await openCustomize(tester);
      for (final key in HomeWidgetKey.values) {
        await tester.tap(find.byKey(Key('home-visible-${key.id}')));
        await tester.pump();
      }
      await save(tester);

      expect(
        find.text('All cards are hidden. Tap Customize to show them.'),
        findsOneWidget,
      );
    });
  });

  group('HomeLayoutRepository', () {
    test('sem nada salvo devolve o padrão', () async {
      final layout = await layoutRepository.load();

      expect(
        [for (final c in layout) c.key],
        [for (final c in defaultHomeLayout()) c.key],
      );
    });

    test('JSON corrompido no banco não quebra: volta ao padrão', () async {
      final db = await AppDatabase.instance();
      await db.insert('app_settings', {
        'key': 'home_layout',
        'value': '{{ lixo',
      });

      final layout = await layoutRepository.load();

      expect(layout, hasLength(HomeWidgetKey.values.length));
      expect(layout.every((c) => c.visible), isTrue);
    });

    test('salvar duas vezes substitui, não duplica', () async {
      final first = defaultHomeLayout();
      await layoutRepository.save(first);
      await layoutRepository.save(
        first.reversed.map((c) => c.copyWith(visible: false)).toList(),
      );

      final layout = await layoutRepository.load();

      expect(layout.first.key, HomeWidgetKey.twr);
      expect(layout.every((c) => !c.visible), isTrue);
    });
  });

  // P37 e: a barra de alocação usa `(share * 1000).round()`, e `NaN.round()` lança. Um ativo de
  // valor Infinity (10 × 1e308) dá `Infinity / Infinity = NaN` no `share` dele.
  List<int> allocationFlexes(WidgetTester tester) => tester
      .widgetList<Expanded>(
        find.byWidgetPredicate((w) => w is Expanded && w.child is Container),
      )
      .map((e) => e.flex)
      .toList();

  group('P37 e: barra de alocação com valor não finito', () {
    testWidgets('ativo de valor Infinity não lança, a barra é neutra e as duas linhas aparecem', (
      tester,
    ) async {
      await pumpHome(
        tester,
        loadPositions: () async => [
          row('PETR4', quantity: 10, avg: 20, price: 1e308),
          row('AAPL', currency: 'USD', quantity: 2, avg: 10, price: 12),
        ],
      );

      expect(tester.takeException(), isNull);
      // premissa: a Home montou e a alocação tem as duas classes
      expect(has('home-allocation-row-acao_br'), isTrue);
      expect(has('home-allocation-row-acao_internacional'), isTrue);
      // com o total não finito nenhuma proporção é conhecida: sem fatias, só o bloco neutro
      expect(allocationFlexes(tester), isEmpty);
      expect(has('home-allocation-bar-neutral'), isTrue);
      // o bloco é visível: altura 14, largura do ClipRRect da barra e a cor neutra do tema
      final neutral = find.byKey(const Key('home-allocation-bar-neutral'));
      final bar = find.ancestor(of: neutral, matching: find.byType(ClipRRect));
      expect(tester.getSize(neutral).height, 14);
      expect(tester.getSize(neutral).width, tester.getSize(bar.first).width);
      expect(tester.getSize(neutral).width, greaterThan(0));
      expect(
        tester.widget<Container>(neutral).color,
        Theme.of(tester.element(neutral)).colorScheme.outlineVariant,
      );
    });

    // O percentual da legenda é o último Text da linha (o nome da classe vem antes).
    String legendPercent(WidgetTester tester, String rowKey) => tester
        .widgetList<Text>(
          find.descendant(of: find.byKey(Key(rowKey)), matching: find.byType(Text)),
        )
        .last
        .data!;

    // Com o total Infinity a fatia finita (R$ 120) tem share 120/Infinity = 0, mas "0,0%" afirma
    // um número que não existe: a proporção real é desconhecida. Toda a legenda escreve "—".
    testWidgets('legenda: com o total não finito todo percentual escreve "—"', (tester) async {
      await pumpHome(
        tester,
        loadPositions: () async => [
          row('PETR4', quantity: 10, avg: 20, price: 1e308),
          row('AAPL', currency: 'USD', quantity: 2, avg: 10, price: 12),
        ],
      );

      expect(has('home-allocation-row-acao_br'), isTrue);
      expect(has('home-allocation-row-acao_internacional'), isTrue);
      expect(legendPercent(tester, 'home-allocation-row-acao_br'), '—');
      expect(legendPercent(tester, 'home-allocation-row-acao_internacional'), '—');
    });

    // Nenhum ativo é Infinity (R$ 1e308 e US$ 2e307 × 5 = R$ 1e308), mas o total estoura: as duas
    // fatias são finitas, com share 0, e a legenda diria "0,0%" para as duas.
    testWidgets('legenda: duas classes finitas cuja soma estoura escrevem "—" nas duas', (
      tester,
    ) async {
      await pumpHome(
        tester,
        loadPositions: () async => [
          row('PETR4', quantity: 1, avg: 20, price: 1e308),
          row('AAPL', currency: 'USD', quantity: 1, avg: 10, price: 2e307),
        ],
      );

      expect(tester.takeException(), isNull);
      expect(has('home-allocation-row-acao_br'), isTrue);
      expect(has('home-allocation-row-acao_internacional'), isTrue);
      expect(legendPercent(tester, 'home-allocation-row-acao_br'), '—');
      expect(legendPercent(tester, 'home-allocation-row-acao_internacional'), '—');
      expect(allocationFlexes(tester), isEmpty);
      expect(has('home-allocation-bar-neutral'), isTrue);
    });

    testWidgets('controle: valores finitos dividem a barra e a legenda pela proporção', (tester) async {
      await pumpHome(tester);

      expect(tester.takeException(), isNull);
      // PETR4 10 × 25 = 250 e AAPL 2 × 12 × 5 = 120: 250/370 e 120/370 de 1000
      expect(allocationFlexes(tester), [676, 324]);
      expect(has('home-allocation-bar-neutral'), isFalse);
      // a guarda da legenda não pode ser larga demais: carteira normal mostra o percentual
      expect(legendPercent(tester, 'home-allocation-row-acao_br'), '67,6%');
      expect(legendPercent(tester, 'home-allocation-row-acao_internacional'), '32,4%');
    });

    // Uma classe só, total finito: a guarda da legenda e da barra não pode ser larga demais. (Não
    // usa 1e308: o valor por extenso tem 300+ dígitos e estoura o layout dos cards, achado à parte.)
    testWidgets('controle: uma classe só com total finito mostra 100,0% e a barra cheia', (
      tester,
    ) async {
      await pumpHome(
        tester,
        loadPositions: () async => [row('PETR4', quantity: 1, avg: 20, price: 1000)],
      );

      expect(tester.takeException(), isNull);
      expect(has('home-allocation-row-acao_br'), isTrue); // premissa: o card de alocação montou
      expect(legendPercent(tester, 'home-allocation-row-acao_br'), '100,0%');
      expect(allocationFlexes(tester), [1000]);
      expect(has('home-allocation-bar-neutral'), isFalse);
    });
  });
}
