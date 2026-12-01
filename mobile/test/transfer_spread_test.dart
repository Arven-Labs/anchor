import 'package:flutter_test/flutter_test.dart';

import 'package:anchor_mobile/domain/fx_history.dart';
import 'package:anchor_mobile/domain/transfer_spread.dart';

// Porta de `desktop/src/finances/transferSpread.ts` (lido em 2026-12-01):
//   effective = incoming / out
//   percent   = (1 - effective / reference) * 100      (positivo = rendeu menos que a referência)
//   amount    = out - incoming / reference             (na moeda de origem)
// `reference` e `effective` são "moeda de destino por 1 da de origem".
// Os números abaixo saem dessa fórmula, não de memória.
void main() {
  group('transferSpread', () {
    test('recebeu menos que a referência: spread positivo, em % e na moeda de origem', () {
      // R$ 1.000 enviados, US$ 190 recebidos, referência 1 BRL = 0,2 USD (efetiva 0,19).
      final spread = transferSpread(1000, 190, 0.2)!;
      expect(spread.percent, closeTo(5.0, 1e-9));
      expect(spread.amount, closeTo(50.0, 1e-9));
    });

    test('recebeu mais que a referência: spread negativo', () {
      // Efetiva 0,21 contra 0,2.
      final spread = transferSpread(1000, 210, 0.2)!;
      expect(spread.percent, closeTo(-5.0, 1e-9));
      expect(spread.amount, closeTo(-50.0, 1e-9));
    });

    test('igual à referência: spread zero', () {
      final spread = transferSpread(1000, 200, 0.2)!;
      expect(spread.percent, closeTo(0.0, 1e-9));
      expect(spread.amount, closeTo(0.0, 1e-9));
    });

    test('valores grandes de destino (USD para PYG): o percentual é da taxa, o valor é da origem', () {
      // 100 USD enviados, 740.000 PYG recebidos, referência 7.500 PYG por USD (efetiva 7.400).
      final spread = transferSpread(100, 740000, 7500)!;
      expect(spread.percent, closeTo(1.3333333333, 1e-6));
      expect(spread.amount, closeTo(1.3333333333, 1e-6));
    });

    test('entrada inválida não gera spread', () {
      expect(transferSpread(0, 190, 0.2), isNull, reason: 'enviado zero');
      expect(transferSpread(-1, 190, 0.2), isNull, reason: 'enviado negativo');
      expect(transferSpread(1000, 0, 0.2), isNull, reason: 'recebido zero');
      expect(transferSpread(1000, 190, 0), isNull, reason: 'referência zero');
      expect(transferSpread(1000, 190, -0.2), isNull, reason: 'referência negativa');
      expect(transferSpread(1000, 190, double.nan), isNull, reason: 'referência NaN');
      expect(transferSpread(1000, 190, double.infinity), isNull, reason: 'referência infinita');
      expect(transferSpread(double.nan, 190, 0.2), isNull, reason: 'enviado NaN');
      expect(transferSpread(1000, double.nan, 0.2), isNull, reason: 'recebido NaN');
    });
  });

  group('referenceRate (cruza as séries MOEDA/BRL)', () {
    final day = DateTime.utc(2026, 1, 10);
    FxHistory at(DateTime d, double rate) => FxHistory([(d, rate)]);

    test('BRL para USD: 1 / (BRL por USD)', () {
      final rate = referenceRate(
        from: 'BRL',
        to: 'USD',
        date: day,
        seriesToBrl: {'USD': at(day, 5.0)},
      );
      expect(rate, closeTo(0.2, 1e-9));
    });

    test('USD para BRL: BRL por USD', () {
      final rate = referenceRate(
        from: 'USD',
        to: 'BRL',
        date: day,
        seriesToBrl: {'USD': at(day, 5.0)},
      );
      expect(rate, closeTo(5.0, 1e-9));
    });

    test('EUR para USD: divide a perna da origem pela do destino, não o contrário', () {
      // 1 EUR = R$ 6,00 e 1 USD = R$ 5,00, então 1 EUR = 1,2 USD.
      final rate = referenceRate(
        from: 'EUR',
        to: 'USD',
        date: day,
        seriesToBrl: {'EUR': at(day, 6.0), 'USD': at(day, 5.0)},
      );
      expect(rate, closeTo(1.2, 1e-9));
    });

    test('a perna da ORIGEM a mais de 3 dias invalida a referência, mesmo com a do destino em dia', () {
      final rate = referenceRate(
        from: 'EUR',
        to: 'USD',
        date: day,
        seriesToBrl: {'EUR': at(DateTime.utc(2026, 1, 5), 6.0), 'USD': at(day, 5.0)},
      );
      expect(rate, isNull);
    });

    test('a perna do DESTINO a mais de 3 dias invalida a referência, mesmo com a da origem em dia', () {
      final rate = referenceRate(
        from: 'EUR',
        to: 'USD',
        date: day,
        seriesToBrl: {'EUR': at(day, 6.0), 'USD': at(DateTime.utc(2026, 1, 5), 5.0)},
      );
      expect(rate, isNull);
    });

    test('ponto exatamente a 3 dias vale', () {
      final rate = referenceRate(
        from: 'BRL',
        to: 'USD',
        date: day,
        seriesToBrl: {'USD': at(DateTime.utc(2026, 1, 7), 5.0)},
      );
      expect(rate, closeTo(0.2, 1e-9));
    });

    test('ponto a 4 dias não vale: o limite é 3, não 4', () {
      final rate = referenceRate(
        from: 'BRL',
        to: 'USD',
        date: day,
        seriesToBrl: {'USD': at(DateTime.utc(2026, 1, 6), 5.0)},
      );
      expect(rate, isNull);
    });

    test('moeda não BRL sem série (falha de rede) não gera referência', () {
      expect(
        referenceRate(from: 'BRL', to: 'USD', date: day, seriesToBrl: const {}),
        isNull,
      );
      expect(
        referenceRate(from: 'EUR', to: 'USD', date: day, seriesToBrl: {'USD': at(day, 5.0)}),
        isNull,
        reason: 'falta a série do EUR',
      );
    });

    test('série com taxa inválida (zero ou negativa) não gera referência', () {
      expect(
        referenceRate(from: 'BRL', to: 'USD', date: day, seriesToBrl: {'USD': at(day, 0)}),
        isNull,
      );
      expect(
        referenceRate(from: 'USD', to: 'BRL', date: day, seriesToBrl: {'USD': at(day, -5)}),
        isNull,
      );
    });
  });

  group('FxHistory.rateOnWithin (porta de `rate_on_within`, currency_conversion.rs)', () {
    final jan1 = FxHistory([(DateTime.utc(2026, 1, 1), 5.0)]);

    test('ponto dentro do limite', () {
      expect(jan1.rateOnWithin(DateTime(2026, 1, 3), 3), 5.0);
    });

    test('ponto exatamente no limite (4 de janeiro está a 3 dias do 1º)', () {
      expect(jan1.rateOnWithin(DateTime(2026, 1, 4), 3), 5.0);
    });

    test('ponto um dia além do limite não vale', () {
      expect(jan1.rateOnWithin(DateTime(2026, 1, 5), 3), isNull);
    });

    test('ponto depois da data também conta', () {
      final jan10 = FxHistory([(DateTime.utc(2026, 1, 10), 5.0)]);
      expect(jan10.rateOnWithin(DateTime(2026, 1, 8), 3), 5.0);
      expect(jan10.rateOnWithin(DateTime(2026, 1, 5), 3), isNull);
    });

    test('série vazia não tem taxa', () {
      expect(FxHistory(const []).rateOnWithin(DateTime(2026, 1, 3), 3), isNull);
    });

    test('com dois pontos, vale o mais próximo e só se ele estiver no limite', () {
      final two = FxHistory([(DateTime.utc(2026, 1, 1), 5.0), (DateTime.utc(2026, 1, 20), 6.0)]);
      expect(two.rateOnWithin(DateTime(2026, 1, 3), 3), 5.0);
      expect(two.rateOnWithin(DateTime(2026, 1, 18), 3), 6.0);
      expect(two.rateOnWithin(DateTime(2026, 1, 10), 3), isNull, reason: '9 dias do 1º e 10 do 20');
    });
  });
}
