import 'fx_history.dart';

// ESQUELETO (sem corpo): os testes novos falham por asserção; a implementação vem no commit seguinte.

/// Spread estimado de uma transferência entre moedas, contra uma taxa de referência.
class TransferSpread {
  const TransferSpread(this.percent, this.amount);

  final double percent;
  final double amount;
}

/// Distância máxima, em dias, entre a data da transferência e o ponto da série usado como referência.
const referenceMaxGapDays = 3;

TransferSpread? transferSpread(double out, double incoming, double reference) => null;

double? referenceRate({
  required String from,
  required String to,
  required DateTime date,
  required Map<String, FxHistory> seriesToBrl,
}) => null;
