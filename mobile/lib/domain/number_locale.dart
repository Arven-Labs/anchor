// Formatação por idioma (ADR 0001). O domínio recebe o idioma como texto (`pt`, `pt_BR`,
// `en`...) para não depender do Flutter. Só português tem formato próprio (vírgula
// decimal, ponto de milhar, dia/mês/ano); qualquer outro valor segue o inglês.

/// `true` para português (`pt`, `pt_BR`, `pt_PT`).
bool isPortuguese(String locale) => locale == 'pt' || locale.startsWith('pt_');

/// O ponto decimal de um número formatado em Dart (`1.5`) vira o separador do idioma.
String withDecimalSeparator(String dotted, String locale) =>
    isPortuguese(locale) ? dotted.replaceAll('.', ',') : dotted;

/// `toStringAsFixed` que nunca escreve notação científica. O do Dart devolve `1e+21` a partir de
/// 1e21 (com expoente, que o `parseBoundary` não lê); todo double desse tamanho é inteiro, e
/// `BigInt.from` dá os dígitos exatos do valor binário (1e23 sai `99999999999999991611392`).
/// Não finito segue o `toStringAsFixed` (`Infinity`, `NaN`): quem mostra trata antes.
String toFixedPlain(double value, int decimals) {
  if (!value.isFinite || value.abs() < 1e21) return value.toStringAsFixed(decimals);
  final digits = BigInt.from(value).toString();
  return decimals == 0 ? digits : '$digits.${'0' * decimals}';
}

/// `toStringAsFixed` com o separador decimal do [locale] (vírgula em `pt`, ponto no resto).
/// Mesmo arredondamento e mesmo sinal, mas nunca em notação científica (`toFixedPlain`); não
/// agrupa milhar (isso é do `formatMoney`).
String formatFixed(double value, int decimals, {required String locale}) =>
    withDecimalSeparator(value.toStringAsFixed(decimals), locale);
