import 'package:flutter_test/flutter_test.dart';

import 'package:anchor_mobile/domain/crypto_threshold_input.dart';

// Entrada dos limites no celular, sem tela nem banco. A regra de verdade
// (verde diferente de vermelho, finitos) continua no repositório; aqui é só o que
// o diálogo precisa para habilitar o Salvar e dizer a direção.
void main() {
  group('parseBoundary', () {
    test('aceita vírgula ou ponto como separador decimal', () {
      expect(parseBoundary('1,5'), 1.5);
      expect(parseBoundary('1.5'), 1.5);
      expect(parseBoundary('0,25'), 0.25);
    });

    test('aceita sinal, inteiro e espaços nas pontas', () {
      expect(parseBoundary('-0,25'), -0.25);
      expect(parseBoundary('+2'), 2.0);
      expect(parseBoundary(' 3 '), 3.0);
      expect(parseBoundary('75'), 75.0);
      expect(parseBoundary(',5'), 0.5);
    });

    test('recusa vazio, só espaço e texto', () {
      expect(parseBoundary(''), isNull);
      expect(parseBoundary('   '), isNull);
      expect(parseBoundary('abc'), isNull);
      expect(parseBoundary('-'), isNull);
    });

    test('recusa mais de um separador e milhar', () {
      expect(parseBoundary('1,2,3'), isNull);
      expect(parseBoundary('1.000,5'), isNull);
      expect(parseBoundary('1..5'), isNull);
    });

    test('recusa o que o double.tryParse aceitaria mas não é um número digitado', () {
      expect(parseBoundary('NaN'), isNull);
      expect(parseBoundary('Infinity'), isNull);
      expect(parseBoundary('-Infinity'), isNull);
      expect(parseBoundary('1e3'), isNull);
      expect(parseBoundary('0x10'), isNull);
    });

    test('nunca devolve um valor não finito', () {
      // Tantos dígitos que o double estoura para infinito.
      final huge = '9' * 400;
      expect(parseBoundary(huge), isNull);
    });
  });

  group('boundaryDraftError', () {
    test('sem erro com dois números diferentes', () {
      expect(boundaryDraftError('0', '7'), isNull);
      expect(boundaryDraftError('2,5', '-1'), isNull);
    });

    // O domínio devolve um código; o texto (inglês e português) vem do `.arb`.
    test('devolve needTwoNumbers quando um deles não é número', () {
      expect(boundaryDraftError('', '7'), BoundaryDraftError.needTwoNumbers);
      expect(boundaryDraftError('0', 'x'), BoundaryDraftError.needTwoNumbers);
    });

    test('devolve needDifferentNumbers quando são iguais', () {
      expect(boundaryDraftError('5', '5'), BoundaryDraftError.needDifferentNumbers);
      expect(boundaryDraftError('5,0', '5'), BoundaryDraftError.needDifferentNumbers);
    });

    test('dois valores inválidos e iguais pedem números, não "diferentes"', () {
      expect(boundaryDraftError('x', 'x'), BoundaryDraftError.needTwoNumbers);
    });
  });

  group('draftHigherIsBetter', () {
    test('verde acima do vermelho: maior é melhor', () {
      expect(draftHigherIsBetter('2', '0'), isTrue);
    });

    test('verde abaixo do vermelho: menor é melhor', () {
      expect(draftHigherIsBetter('0', '7'), isFalse);
    });

    test('sem direção quando o rascunho não vale', () {
      expect(draftHigherIsBetter('', '7'), isNull);
      expect(draftHigherIsBetter('5', '5'), isNull);
    });
  });

  // A frase "Verde ≥ 2 · Vermelho ≤ 0" saiu do domínio (`describeBands`): o texto é do
  // `.arb` e é coberto em `crypto_labels_test.dart` e no teste da tela de limites.

  group('formatBoundary', () {
    test('inteiro sem casas, em qualquer idioma', () {
      for (final locale in ['pt', 'en']) {
        expect(formatBoundary(7.0, locale: locale), '7', reason: locale);
        expect(formatBoundary(-1.0, locale: locale), '-1', reason: locale);
        expect(formatBoundary(75.0, locale: locale), '75', reason: locale);
      }
    });

    test('pt: vírgula decimal e sem zeros à direita', () {
      expect(formatBoundary(0.5, locale: 'pt'), '0,5');
      expect(formatBoundary(1.25, locale: 'pt'), '1,25');
      expect(formatBoundary(3.10, locale: 'pt'), '3,1');
    });

    test('en: ponto decimal e sem zeros à direita', () {
      expect(formatBoundary(0.5, locale: 'en'), '0.5');
      expect(formatBoundary(1.25, locale: 'en'), '1.25');
      expect(formatBoundary(3.10, locale: 'en'), '3.1');
    });

    test('nunca mostra -0', () {
      for (final locale in ['pt', 'en']) {
        expect(formatBoundary(-0.0, locale: locale), '0', reason: locale);
        expect(formatBoundary(0.0, locale: locale), '0', reason: locale);
      }
    });

    test('valor pequeno não vira zero', () {
      expect(formatBoundary(0.0005, locale: 'pt'), '0,0005');
      expect(formatBoundary(0.0005, locale: 'en'), '0.0005');
    });

    test('número grande sem notação científica e sem separador de milhar', () {
      for (final locale in ['pt', 'en']) {
        expect(formatBoundary(1e15, locale: locale), '1000000000000000', reason: locale);
      }
    });

    // P37 b: `toStringAsFixed(8)` escreve `1e+21` a partir de 1e21, e o `parseBoundary` não lê expoente: o
    // Salvar travava com o texto que o próprio app escreveu. Digitar 22 dígitos já é aceito.
    test('a partir de 1e21 escreve os dígitos, sem notação científica', () {
      for (final locale in ['pt', 'en']) {
        expect(formatBoundary(1e21, locale: locale), '1000000000000000000000', reason: locale);
        expect(formatBoundary(-1e22, locale: locale), '-10000000000000000000000', reason: locale);
        expect(formatBoundary(1e23, locale: locale), '99999999999999991611392', reason: locale);
      }
    });

    test('ida e volta a partir de 1e21: o texto mostrado volta como o mesmo número', () {
      for (final locale in ['pt', 'en']) {
        for (final value in [1e21, -1e21, 1e22, 1e23]) {
          expect(parseBoundary(formatBoundary(value, locale: locale)), value, reason: '$value ($locale)');
        }
      }
    });

    test('ida e volta: o que é mostrado volta como o mesmo número', () {
      for (final locale in ['pt', 'en']) {
        for (final value in [0.0, 7.0, -1.0, 0.5, 1.25, 55.0, 0.0005, 12345.678]) {
          expect(
            parseBoundary(formatBoundary(value, locale: locale)),
            value,
            reason: '$value ($locale)',
          );
        }
      }
    });
  });
}
