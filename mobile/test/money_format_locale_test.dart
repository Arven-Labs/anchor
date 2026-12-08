import 'package:flutter_test/flutter_test.dart';

import 'package:anchor_mobile/domain/general_finance.dart';
import 'package:anchor_mobile/domain/money_format.dart';

// `formatMoney` segue o idioma (ADR 0001) e o `locale` é obrigatório: esquecer é erro de
// compilação, não texto em português por padrão.
void main() {
  group('formatMoney com locale', () {
    test('pt: milhar com ponto e decimal com vírgula', () {
      expect(formatMoney(1234.56, 'USD', locale: 'pt'), 'USD 1.234,56');
      expect(formatMoney(-1234567.891, 'BRL', locale: 'pt'), 'BRL -1.234.567,89');
    });

    test('en: milhar com vírgula e decimal com ponto', () {
      expect(formatMoney(1234.56, 'USD', locale: 'en'), 'USD 1,234.56');
      expect(formatMoney(-1234567.891, 'BRL', locale: 'en'), 'BRL -1,234,567.89');
    });

    test('zero negativo sai como zero nos dois idiomas', () {
      for (final value in [-0.0, -0.004]) {
        expect(formatMoney(value, 'USD', locale: 'pt'), 'USD 0,00', reason: '$value');
        expect(formatMoney(value, 'USD', locale: 'en'), 'USD 0.00', reason: '$value');
      }
    });

    test('arredonda para cima na casa certa e ganha o milhar', () {
      expect(formatMoney(999.999, 'EUR', locale: 'pt'), 'EUR 1.000,00');
      expect(formatMoney(999.999, 'EUR', locale: 'en'), 'EUR 1,000.00');
    });

    test('três dígitos não ganham separador', () {
      expect(formatMoney(999.5, 'USD', locale: 'en'), 'USD 999.50');
      expect(formatMoney(100000, 'USD', locale: 'en'), 'USD 100,000.00');
    });

    test('locale desconhecido cai em inglês', () {
      expect(formatMoney(1234.56, 'USD', locale: 'fr'), 'USD 1,234.56');
    });

    // P26: `toStringAsFixed` devolve notação exponencial (sem ponto) a partir de 1e21. 1e21 e 1e22 são exatamente
    // representáveis como double (5^21 e 5^22 cabem em 53 bits); 1e23 não é, por isso não entra.
    test('en: 1e21 sai com todos os dígitos e sem estourar', () {
      expect(formatMoney(1e21, 'USD', locale: 'en'), 'USD 1,000,000,000,000,000,000,000.00');
    });

    test('pt: 1e21 sai com todos os dígitos e sem estourar', () {
      expect(formatMoney(1e21, 'USD', locale: 'pt'), 'USD 1.000.000.000.000.000.000.000,00');
    });

    test('1e21 negativo leva o sinal uma vez só', () {
      expect(formatMoney(-1e21, 'BRL', locale: 'pt'), 'BRL -1.000.000.000.000.000.000.000,00');
    });

    test('acima do limiar, não só no valor exato: 1e22', () {
      expect(formatMoney(1e22, 'USD', locale: 'en'), 'USD 10,000,000,000,000,000,000,000.00');
    });

    // Caracterização: não mata limiar nenhum (todo limiar >= 2^53 é equivalente), só documenta que o caminho antigo vale.
    test('logo abaixo do limiar o texto é o de antes: 9.99e20', () {
      expect(formatMoney(9.99e20, 'USD', locale: 'en'), 'USD 999,000,000,000,000,000,000.00');
    });

    // 2^52 - 0,5 é exato como double e tem fração: um limiar baixo demais mandaria o valor ao ramo BigInt, que a perderia.
    test('valor grande com fração mantém os centavos: 2^52 - 0,5', () {
      expect(formatMoney(4503599627370495.5, 'USD', locale: 'en'), 'USD 4,503,599,627,370,495.50');
    });

    // P37 (a): Infinity e NaN não lançam; o texto é "<moeda> —", igual nos dois idiomas e sem sinal.
    // O laço coleta todos os casos que falham (e o que lançou), em vez de parar no primeiro.
    test('valor não finito vira "<moeda> —", sem lançar, em pt e en', () {
      String mostrar(double value, String currency, String locale) {
        try {
          return formatMoney(value, currency, locale: locale);
        } catch (e) {
          return 'LANÇOU ${e.runtimeType}';
        }
      }

      final errados = <String>[];
      for (final value in [double.infinity, double.negativeInfinity, double.nan]) {
        for (final locale in ['pt', 'en']) {
          for (final currency in ['USD', 'BRL']) {
            final got = mostrar(value, currency, locale);
            if (got != '$currency —') errados.add('$value $currency $locale: $got');
          }
        }
      }
      expect(errados, isEmpty, reason: errados.join('\n'));
    });

    // Controle: o maior double finito não é tratado como não finito (a guarda não pode pegar o que é número).
    test('o maior double finito ainda sai com todos os dígitos', () {
      final got = formatMoney(double.maxFinite, 'USD', locale: 'en');
      expect(got, startsWith('USD 179,769,313,486,231'));
      expect(got, endsWith('.00'));
    });

    // Espelho do controle: uma guarda alargada só para o lado negativo (`value < -1e300`) passaria no de cima.
    test('o menor double finito ainda sai com sinal e todos os dígitos', () {
      final got = formatMoney(-double.maxFinite, 'USD', locale: 'en');
      expect(got, startsWith('USD -179,769,313,486,231'));
      expect(got, endsWith('.00'));
    });
  });

  group('formatReadingDate', () {
    test('pt: dia/mês/ano; en: mês/dia/ano', () {
      expect(formatReadingDate('2026-10-29', locale: 'pt'), '29/10/2026');
      expect(formatReadingDate('2026-10-29', locale: 'en'), '10/29/2026');
    });

    test('texto fora do formato volta como veio', () {
      for (final locale in ['pt', 'en']) {
        expect(formatReadingDate('hoje', locale: locale), 'hoje');
        expect(formatReadingDate('9/3/2026', locale: locale), '9/3/2026');
        expect(formatReadingDate('', locale: locale), '');
      }
    });
  });
}
