import 'number_locale.dart';

/// Valor com o código da moeda na frente (`USD 1.234,56` em `pt`, `USD 1,234.56` nos
/// outros idiomas), como o `formatMoney` do desktop. Zero negativo (`-0` ou `-0,004`, que
/// arredonda para `-0,00`) sai como `0,00`. Valor não finito (Infinity, NaN) sai como
/// `USD —`, sem sinal: quem põe sinal ou escolhe "mais/menos" por cima do texto trata isso antes.
///
/// [locale] é obrigatório (ADR 0001): esquecer é erro de compilação, não texto em
/// português por padrão.
String formatMoney(double value, String currency, {required String locale}) {
  // Infinity e NaN (um saldo que somou valores perto de 1e308) não têm dígitos: texto fixo, sem sinal.
  if (!value.isFinite) return '—' + currency.substring(currency.length);
  final portuguese = isPortuguese(locale);
  final shown = value.abs() < 0.005 ? 0.0 : value;
  final negative = shown < 0;
  final absolute = shown.abs();
  // `toStringAsFixed` devolve notação exponencial (sem ponto) a partir de 1e21; todo double desse tamanho é inteiro, e
  // `BigInt.from` dá os dígitos exatos do valor binário (1e23 sai 99999999999999991611392).
  final fixed = absolute >= 1e21 ? '${BigInt.from(absolute)}.00' : absolute.toStringAsFixed(2);
  final parts = fixed.split('.');
  final digits = parts[0];
  final grouped = StringBuffer();
  for (var i = 0; i < digits.length; i++) {
    if (i > 0 && (digits.length - i) % 3 == 0) grouped.write(portuguese ? '.' : ',');
    grouped.write(digits[i]);
  }
  return '$currency ${negative ? '-' : ''}$grouped${portuguese ? ',' : '.'}${parts[1]}';
}
