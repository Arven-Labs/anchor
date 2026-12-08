import 'package:flutter_test/flutter_test.dart';

import 'package:anchor_mobile/domain/money_format.dart';
import 'package:anchor_mobile/l10n/app_localizations_en.dart';
import 'package:anchor_mobile/screens/financas_loans_screen.dart';
import 'package:anchor_mobile/screens/home_screen.dart';

// P37 (a), chamadores do `formatMoney` que põem sinal ou escolhem "mais/menos" por cima do texto:
// com valor não finito o sinal e a escolha seriam falsos ("-BRL —" para NaN, "Received less" para NaN).
void main() {
  group('homeProfitAmountLabel', () {
    test('não finito sai só "BRL —", sem sinal, em pt e en', () {
      final errados = <String>[];
      for (final value in [double.infinity, double.negativeInfinity, double.nan]) {
        for (final locale in ['pt', 'en']) {
          final got = homeProfitAmountLabel(value, 'BRL', locale: locale);
          if (got != 'BRL —') errados.add('$value $locale: $got');
        }
      }
      expect(errados, isEmpty, reason: errados.join('\n'));
    });

    test('finito continua com sinal: +70, -30 e zero', () {
      expect(homeProfitAmountLabel(70, 'BRL', locale: 'pt'), '+BRL 70,00');
      expect(homeProfitAmountLabel(-30, 'BRL', locale: 'en'), '-BRL 30.00');
      expect(homeProfitAmountLabel(0, 'BRL', locale: 'en'), '+BRL 0.00');
    });
  });

  group('loanExtraLine', () {
    final l = AppLocalizationsEn();
    String money(double value) => formatMoney(value, 'BRL', locale: 'en');

    test('NaN (inf - inf) não afirma nem "a mais" nem "a menos": sem linha', () {
      expect(loanExtraLine(l, double.nan, money), isNull);
    });

    test('Infinity é "a mais" e -Infinity é "a menos", com o texto "BRL —"', () {
      expect(loanExtraLine(l, double.infinity, money), 'Received more: BRL —');
      expect(loanExtraLine(l, double.negativeInfinity, money), 'Received less: BRL —');
    });

    test('finito: zero sem linha, positivo a mais, negativo a menos (valor absoluto)', () {
      expect(loanExtraLine(l, 0, money), isNull);
      expect(loanExtraLine(l, 5, money), 'Received more: BRL 5.00');
      expect(loanExtraLine(l, -5, money), 'Received less: BRL 5.00');
    });
  });
}
