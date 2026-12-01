import 'dart:io';

import 'package:flutter_test/flutter_test.dart';
import 'package:sqflite/sqflite.dart';

import 'package:anchor_mobile/data/db.dart';
import 'package:anchor_mobile/domain/finance_error.dart';
import 'package:anchor_mobile/domain/general_finance.dart';
import 'package:anchor_mobile/models/bank_account.dart';
import 'package:anchor_mobile/models/general_transaction.dart';
import 'package:anchor_mobile/services/general_finance_repository.dart';

// Referência de câmbio gravada na transferência (schema v28): a coluna `fx_reference_rate` só na
// perna de saída, a recusa de referência inválida, o spread lido pelas duas pernas e a migração
// do banco da v27. Dados fictícios; os números do spread vêm do `transferSpread.ts` do desktop e
// do `transfer_spread_test.dart` (100 enviados, 115 recebidos, referência 1,15).
void main() {
  final repository = GeneralFinanceRepository();
  late Directory dir;

  setUp(() async {
    dir = await Directory.systemTemp.createTemp('anchor-transfer-reference-test-');
    await databaseFactory.setDatabasesPath(dir.path);
    await AppDatabase.resetForTest();
  });

  tearDown(() async {
    await AppDatabase.resetForTest();
    await dir.delete(recursive: true);
  });

  Future<int> account(String nome, String currency) => repository.insertAccount(
    BankAccount(nome: nome, titular: 'Eu', currency: currency, createdAt: DateTime(2026, 1, 1)),
  );

  // Contas BRL e USD e a transferência entre elas; devolve o id da perna de saída.
  Future<({int brl, int usd, int transferId})> transfer({
    required double out,
    required double incoming,
    double? reference,
    List<TransferCost> costs = const [],
  }) async {
    final brl = await account('Alfa', 'BRL');
    final usd = await account('Beta', 'USD');
    final transferId = await repository.createTransfer(
      fromAccountId: brl,
      toAccountId: usd,
      valorSaida: out,
      valorEntrada: incoming,
      date: '2026-03-10',
      costs: costs,
      fxReference: reference,
    );
    return (brl: brl, usd: usd, transferId: transferId);
  }

  Future<List<String>> columnsOfGeneralTransactions() async {
    final db = await AppDatabase.instance();
    final info = await db.rawQuery('PRAGMA table_info(general_transactions)');
    return [for (final row in info) row['name'] as String];
  }

  test('M1: a referência fica só na perna de saída; entrada e custo ficam sem ela', () async {
    await transfer(
      out: 1000,
      incoming: 190,
      reference: 0.2,
      costs: [const TransferCost(TransferCostKind.iof, 5)],
    );

    final all = await repository.listTransactions();
    GeneralTransaction of(GeneralTransactionType type) => all.singleWhere((t) => t.type == type);

    expect(all, hasLength(3));
    expect(of(GeneralTransactionType.transferenciaSaida).fxReferenceRate, 0.2);
    expect(of(GeneralTransactionType.transferenciaEntrada).fxReferenceRate, isNull);
    expect(of(GeneralTransactionType.despesa).fxReferenceRate, isNull);
  });

  test('M2: transferência na mesma moeda não grava referência', () async {
    final a = await account('Alfa', 'BRL');
    final b = await account('Beta', 'BRL');

    await repository.createTransfer(
      fromAccountId: a,
      toAccountId: b,
      valorSaida: 100,
      valorEntrada: 100,
      date: '2026-03-10',
      fxReference: 1.15,
    );

    final all = await repository.listTransactions();
    expect(all, hasLength(2));
    expect(all.every((t) => t.fxReferenceRate == null), isTrue);
  });

  test('M3: referência zero, negativa, NaN ou infinita é recusada e nada é gravado', () async {
    final brl = await account('Alfa', 'BRL');
    final usd = await account('Beta', 'USD');
    final failures = <String>[];

    for (final bad in [0.0, -1.0, double.nan, double.infinity, double.negativeInfinity]) {
      Object? thrown;
      try {
        await repository.createTransfer(
          fromAccountId: brl,
          toAccountId: usd,
          valorSaida: 100,
          valorEntrada: 115,
          date: '2026-03-10',
          fxReference: bad,
        );
      } on Object catch (e) {
        thrown = e;
      }
      final recused =
          thrown is FinanceArgumentError &&
          thrown.code == FinanceErrorCode.transferAmountsMustBePositive;
      final stored = (await repository.listTransactions()).length;
      if (!recused || stored != 0) {
        failures.add('referência $bad: recusou=$recused, linhas gravadas=$stored');
      }
    }

    expect(failures, isEmpty);
  });

  test('M4: o spread sai pelas duas pernas, igual, para 110 recebidos e referência 1,15', () async {
    final t = await transfer(out: 100, incoming: 110, reference: 1.15);

    final fromBrl = await repository.transferSpreads(accountId: t.brl);
    final fromUsd = await repository.transferSpreads(accountId: t.usd);

    final outLeg = (await repository.listTransactions(accountId: t.brl)).single;
    final inLeg = (await repository.listTransactions(accountId: t.usd)).single;
    // (1 - (110/100)/1,15) * 100 = 4,3478...%, e 100 - 110/1,15 = 4,3478... na moeda de origem.
    expect(fromBrl.keys, [outLeg.id]);
    expect(fromUsd.keys, [inLeg.id]);
    expect(fromBrl[outLeg.id]!.spread.percent, closeTo(4.3478, 0.0001));
    expect(fromBrl[outLeg.id]!.spread.amount, closeTo(4.3478, 0.0001));
    expect(fromUsd[inLeg.id]!.spread.percent, closeTo(4.3478, 0.0001));
    expect(fromUsd[inLeg.id]!.spread.amount, closeTo(4.3478, 0.0001));
    // O valor do spread é na moeda de ORIGEM, também na perna que mora na conta em dólar.
    expect(fromBrl[outLeg.id]!.currency, 'BRL');
    expect(fromUsd[inLeg.id]!.currency, 'BRL');
  });

  test('M5: recebendo mais que a referência, o spread sai negativo', () async {
    final t = await transfer(out: 100, incoming: 120, reference: 1.15);

    final spread = (await repository.transferSpreads(accountId: t.brl)).values.single;

    // (1 - 1,2/1,15) * 100 = -4,3478...%
    expect(spread.spread.percent, closeTo(-4.3478, 0.0001));
    expect(spread.spread.amount, closeTo(-4.3478, 0.0001));
  });

  test('M6: 100 enviados, 115 recebidos e referência 1,15 dão spread zero, não ausente', () async {
    final t = await transfer(out: 100, incoming: 115, reference: 1.15);

    final spreads = await repository.transferSpreads(accountId: t.brl);

    expect(spreads, hasLength(1));
    expect(spreads.values.single.spread.percent.abs(), lessThan(1e-9));
  });

  test('M7: transferência sem referência (antiga ou digitada vazia) não tem spread', () async {
    final t = await transfer(out: 100, incoming: 110);

    expect(await repository.transferSpreads(accountId: t.brl), isEmpty);
    expect(await repository.transferSpreads(accountId: t.usd), isEmpty);
  });

  test('M8: o spread de uma conta traz só as pernas dela', () async {
    final t = await transfer(out: 100, incoming: 110, reference: 1.15);
    final other = await account('Gama', 'EUR');
    await repository.createTransfer(
      fromAccountId: t.brl,
      toAccountId: other,
      valorSaida: 50,
      valorEntrada: 8,
      date: '2026-03-11',
      fxReference: 0.17,
    );

    final usd = await repository.transferSpreads(accountId: t.usd);
    final eur = await repository.transferSpreads(accountId: other);
    final brl = await repository.transferSpreads(accountId: t.brl);

    expect(usd, hasLength(1));
    expect(eur, hasLength(1));
    expect(brl, hasLength(2));
    // 50 BRL -> 8 EUR a 0,17: (1 - (8/50)/0,17) * 100 = 5,8823...%
    expect(eur.values.single.spread.percent, closeTo(5.8823, 0.0001));
  });

  test('M9: apagar uma perna apaga a outra e o spread some das duas contas', () async {
    final t = await transfer(out: 100, incoming: 110, reference: 1.15);
    final outLeg = (await repository.listTransactions(accountId: t.brl)).single;

    await repository.deleteTransaction(outLeg.id!);

    expect(await repository.transferSpreads(accountId: t.brl), isEmpty);
    expect(await repository.transferSpreads(accountId: t.usd), isEmpty);
  });

  test('M10: um banco novo já nasce com a coluna da referência', () async {
    await account('Alfa', 'BRL');

    expect(await columnsOfGeneralTransactions(), contains('fx_reference_rate'));
  });

  test('M11: um banco da v27 migra para a v28 com a coluna e os dados intactos', () async {
    // O banco como o app o deixava na v27: só o que a migração e a leitura precisam.
    final old = await databaseFactory.openDatabase(
      '${dir.path}/anchor_mobile.db',
      options: OpenDatabaseOptions(
        version: 27,
        onCreate: (db, _) async {
          await db.execute('''
            CREATE TABLE bank_accounts (
              id INTEGER PRIMARY KEY AUTOINCREMENT,
              nome TEXT NOT NULL,
              titular TEXT NOT NULL,
              currency TEXT NOT NULL,
              created_at TEXT NOT NULL
            )
          ''');
          await db.execute('''
            CREATE TABLE general_transactions (
              id INTEGER PRIMARY KEY AUTOINCREMENT,
              bank_account_id INTEGER NOT NULL,
              transaction_type TEXT NOT NULL,
              valor REAL NOT NULL,
              transaction_date TEXT NOT NULL,
              notes TEXT,
              created_at TEXT NOT NULL,
              category_id INTEGER,
              transfer_id INTEGER
            )
          ''');
          await db.insert('bank_accounts', {
            'nome': 'Alfa',
            'titular': 'Eu',
            'currency': 'BRL',
            'created_at': '2026-01-01T00:00:00.000',
          });
          await db.insert('bank_accounts', {
            'nome': 'Beta',
            'titular': 'Eu',
            'currency': 'USD',
            'created_at': '2026-01-01T00:00:00.000',
          });
          Map<String, Object?> leg(int account, String type, double valor, {int? transferId}) => {
            'bank_account_id': account,
            'transaction_type': type,
            'valor': valor,
            'transaction_date': '2026-03-10',
            'created_at': '2026-03-10T00:00:00.000',
            'transfer_id': transferId,
          };
          await db.insert('general_transactions', leg(1, 'transferencia_saida', 100, transferId: 1));
          await db.insert('general_transactions', leg(2, 'transferencia_entrada', 115, transferId: 1));
          await db.insert('general_transactions', leg(1, 'despesa', 5, transferId: 1));
        },
      ),
    );
    await old.close();

    final all = await repository.listTransactions();

    expect(await columnsOfGeneralTransactions(), contains('fx_reference_rate'));
    expect(all, hasLength(3));
    expect(all.map((t) => t.valor).toSet(), {100, 115, 5});
    expect(all.every((t) => t.fxReferenceRate == null), isTrue);
    expect(await repository.transferSpreads(accountId: 1), isEmpty);
  });
}
