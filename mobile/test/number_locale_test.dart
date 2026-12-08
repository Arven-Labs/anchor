import 'package:flutter_test/flutter_test.dart';

import 'package:anchor_mobile/domain/number_locale.dart';

// `formatFixed` troca só o separador decimal do `toStringAsFixed` (ADR 0001). Não agrupa
// milhar: é o que o Portfolio já fazia, e o agrupamento é do `formatMoney`.
void main() {
  group('formatFixed', () {
    test('pt: vírgula decimal', () {
      expect(formatFixed(3.14159, 2, locale: 'pt'), '3,14');
      expect(formatFixed(2.5, 2, locale: 'pt'), '2,50');
      expect(formatFixed(23.3333, 1, locale: 'pt'), '23,3');
    });

    test('en: ponto decimal', () {
      expect(formatFixed(3.14159, 2, locale: 'en'), '3.14');
      expect(formatFixed(2.5, 2, locale: 'en'), '2.50');
      expect(formatFixed(23.3333, 1, locale: 'en'), '23.3');
    });

    test('sem casas decimais não tem separador nenhum', () {
      for (final locale in ['pt', 'en']) {
        expect(formatFixed(10, 0, locale: locale), '10', reason: locale);
        expect(formatFixed(10.4, 0, locale: locale), '10', reason: locale);
      }
    });

    test('não agrupa milhar, em nenhum idioma', () {
      expect(formatFixed(1234567.891, 2, locale: 'pt'), '1234567,89');
      expect(formatFixed(1234567.891, 2, locale: 'en'), '1234567.89');
    });

    test('mantém o sinal e o arredondamento do toStringAsFixed', () {
      for (final value in [-1.005, -0.5, 0.125, 70000.5, 1e-7]) {
        for (final decimals in [0, 1, 2, 3]) {
          expect(
            formatFixed(value, decimals, locale: 'en'),
            value.toStringAsFixed(decimals),
            reason: '$value / $decimals',
          );
          expect(
            formatFixed(value, decimals, locale: 'pt'),
            value.toStringAsFixed(decimals).replaceAll('.', ','),
            reason: '$value / $decimals',
          );
        }
      }
    });

    test('locale desconhecido cai em inglês; pt_BR vale como pt', () {
      expect(formatFixed(2.5, 2, locale: 'fr'), '2.50');
      expect(formatFixed(2.5, 2, locale: 'pt_BR'), '2,50');
    });

    // P37 c: `toStringAsFixed` escreve `1e+21` a partir de 1e21. 1e21 e 1e22 são exatamente
    // representáveis como double; 1e23 não é, e os dígitos são os do valor binário.
    test('a partir de 1e21 escreve todos os dígitos, sem notação científica', () {
      expect(formatFixed(1e21, 2, locale: 'en'), '1000000000000000000000.00');
      expect(formatFixed(1e21, 2, locale: 'pt'), '1000000000000000000000,00');
      expect(formatFixed(1e22, 2, locale: 'en'), '10000000000000000000000.00');
      expect(formatFixed(1e23, 2, locale: 'en'), '99999999999999991611392.00');
    });

    test('a partir de 1e21 as casas pedidas continuam valendo (0, 1 e 8)', () {
      expect(formatFixed(1e21, 0, locale: 'en'), '1000000000000000000000');
      expect(formatFixed(1e21, 1, locale: 'pt'), '1000000000000000000000,0');
      expect(formatFixed(1e21, 8, locale: 'en'), '1000000000000000000000.00000000');
    });

    test('1e21 negativo leva o sinal uma vez só', () {
      expect(formatFixed(-1e21, 2, locale: 'en'), '-1000000000000000000000.00');
      expect(formatFixed(-1e22, 0, locale: 'pt'), '-10000000000000000000000');
    });

    test('o maior double finito sai com 309 dígitos exatos', () {
      final text = toFixedPlain(double.maxFinite, 0);
      expect(text.length, 309);
      expect(text, startsWith('17976931348623157'));
      expect(formatFixed(double.maxFinite, 2, locale: 'en'), '$text.00');
    });

    // Caracterização (passa de primeira): abaixo de 1e21 a função devolve o próprio `toStringAsFixed`.
    test('logo abaixo de 1e21 segue o toStringAsFixed', () {
      // Dart não tem `nextDown`: entre 2^69 e 2^70 o passo entre doubles é 2^17 = 131072, então
      // `1e21 - 131072` é o maior double abaixo de 1e21.
      const justBelow = 1e21 - 131072;
      for (final value in [1e20, justBelow, -justBelow]) {
        expect(formatFixed(value, 2, locale: 'en'), value.toStringAsFixed(2), reason: '$value');
      }
    });

    test('não finito não lança e segue o toStringAsFixed (quem mostra trata antes)', () {
      expect(formatFixed(double.infinity, 2, locale: 'en'), 'Infinity');
      expect(formatFixed(double.negativeInfinity, 2, locale: 'en'), '-Infinity');
      expect(formatFixed(double.nan, 2, locale: 'en'), 'NaN');
    });
  });

  group('toFixedPlain', () {
    test('é o toStringAsFixed abaixo de 1e21', () {
      for (final value in [0.0, -0.0, 2.5, -1.005, 70000.5, 1e-7, 1e20]) {
        for (final decimals in [0, 2, 8]) {
          expect(toFixedPlain(value, decimals), value.toStringAsFixed(decimals), reason: '$value / $decimals');
        }
      }
    });

    test('a partir de 1e21 escreve os dígitos exatos do valor binário', () {
      expect(toFixedPlain(1e21, 2), '1000000000000000000000.00');
      expect(toFixedPlain(-1e21, 2), '-1000000000000000000000.00');
      expect(toFixedPlain(1e23, 0), '99999999999999991611392');
    });

    test('não finito não lança', () {
      expect(toFixedPlain(double.infinity, 2), 'Infinity');
      expect(toFixedPlain(double.nan, 2), 'NaN');
    });
  });
}
