import 'fx_history.dart';

// Spread estimado de uma transferência entre moedas, contra uma taxa de referência. Porta de
// `desktop/src/finances/transferSpread.ts`. É só informação: o spread já está dentro do valor recebido,
// então nada daqui vira lançamento nem muda saldo.

/// `percent` positivo = a transferência rendeu menos que a referência; negativo = rendeu mais.
/// `amount` é na moeda de origem: o que saiu menos o que o recebido valeria à referência.
class TransferSpread {
  const TransferSpread(this.percent, this.amount);

  final double percent;
  final double amount;
}

/// Distância máxima, em dias, entre a data da transferência e o ponto da série usado como referência
/// (`REFERENCE_MAX_GAP_DAYS` do desktop).
const referenceMaxGapDays = 3;

/// `reference` e a taxa efetiva (`incoming / out`) estão na mesma unidade: moeda de destino por 1 da de
/// origem. `null` com qualquer valor que não seja positivo e finito.
TransferSpread? transferSpread(double out, double incoming, double reference) {
  if (!(out > 0) || !(incoming > 0) || !(reference > 0) || !reference.isFinite) return null;
  final effective = incoming / out;
  return TransferSpread((1 - effective / reference) * 100, out - incoming / reference);
}

/// Quanto vale 1 `from` em `to` na `date`, cruzando as séries MOEDA/BRL (o Yahoo do mobile só cota pares
/// com o real): `(from em reais) ÷ (to em reais)`. O real vale 1. As duas pernas precisam ter um ponto a
/// até [referenceMaxGapDays] da data: o ponto próximo de uma não pode mascarar a distância da outra.
/// `null` quando falta a série de uma moeda que não é o real, ou a taxa não é utilizável.
double? referenceRate({
  required String from,
  required String to,
  required DateTime date,
  required Map<String, FxHistory> seriesToBrl,
}) {
  double? legInBrl(String currency) {
    if (currency == 'BRL') return 1;
    final rate = seriesToBrl[currency]?.rateOnWithin(date, referenceMaxGapDays);
    return rate != null && rate.isFinite && rate > 0 ? rate : null;
  }

  final fromInBrl = from == 'BRL' ? 1.0 : seriesToBrl[from]?.rateOn(date);
  final toInBrl = legInBrl(to);
  if (fromInBrl == null || toInBrl == null) return null;
  return fromInBrl / toInBrl;
}
