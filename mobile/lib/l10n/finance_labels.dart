import '../domain/finance_error.dart';
import '../domain/generated_tx_info.dart';
import '../domain/liability.dart';
import '../domain/number_locale.dart';
import '../domain/transfer_spread.dart';
import '../models/general_transaction.dart';
import 'app_localizations.dart';

// Textos de Finanças (ADR 0001): erro por código, tipo de lançamento e nome de moeda. Um
// `switch` sem `default` nos enums faz o analisador acusar um valor novo sem texto.

String _financeCodeText(AppLocalizations l, FinanceErrorCode code, Map<String, String> args) =>
    switch (code) {
      FinanceErrorCode.unknownCurrency => l.finErrUnknownCurrency(args['currency'] ?? ''),
      FinanceErrorCode.amountMustBePositive => l.finErrAmountMustBePositive,
      FinanceErrorCode.invalidDate => l.finErrInvalidDate(args['date'] ?? ''),
      FinanceErrorCode.manualTypeOnly => l.finErrManualTypeOnly,
      FinanceErrorCode.liabilityNameRequired => l.finErrLiabilityNameRequired,
      FinanceErrorCode.borrowerNameRequired => l.finErrBorrowerNameRequired,
      FinanceErrorCode.principalMustBePositive => l.finErrPrincipalMustBePositive,
      FinanceErrorCode.termMustBePositive => l.finErrTermMustBePositive,
      FinanceErrorCode.negativeMonthlyRate => l.finErrNegativeMonthlyRate,
      FinanceErrorCode.repaidAmountMustBePositive => l.finErrRepaidAmountMustBePositive,
      FinanceErrorCode.receivedAmountNegative => l.finErrReceivedAmountNegative,
      FinanceErrorCode.loanCurrencyMismatch => l.finErrLoanCurrencyMismatch(
        args['loanCurrency'] ?? '',
        args['accountCurrency'] ?? '',
      ),
      FinanceErrorCode.categoryNameRequired => l.finErrCategoryNameRequired,
      FinanceErrorCode.categoryLimitMustBePositive => l.finErrCategoryLimitMustBePositive,
      FinanceErrorCode.categoryNameTaken => l.finErrCategoryNameTaken(args['nome'] ?? ''),
      FinanceErrorCode.transferAmountsMustBePositive => l.finErrTransferAmountsMustBePositive,
      FinanceErrorCode.transferSameAccount => l.finErrTransferSameAccount,
      FinanceErrorCode.transferSameCurrencyAmountsDiffer => l.finErrTransferSameCurrencyAmountsDiffer,
      FinanceErrorCode.accountNotFound => l.finErrAccountNotFound,
      FinanceErrorCode.accountCurrencyLocked => l.finErrAccountCurrencyLocked,
      FinanceErrorCode.borrowerHasLoans => l.finErrBorrowerHasLoans,
      FinanceErrorCode.borrowerNotFound => l.finErrBorrowerNotFound,
      FinanceErrorCode.loanNotFound => l.finErrLoanNotFound,
      FinanceErrorCode.linkedTransactionLocked => l.finErrLinkedTransactionLocked,
      FinanceErrorCode.balanceMustBeNonNegative => l.finErrBalanceMustBeNonNegative,
      FinanceErrorCode.dateInFuture => l.finErrDateInFuture(args['date'] ?? ''),
      FinanceErrorCode.nothingToReconcile => l.finErrNothingToReconcile,
      FinanceErrorCode.bankBalanceBelowLedger => l.finErrBankBalanceBelowLedger,
      FinanceErrorCode.selicNotCovered => l.finErrSelicNotCovered(args['from'] ?? '', args['to'] ?? ''),
      FinanceErrorCode.pctOfCdiOutOfRange => l.finErrPctOfCdiOutOfRange,
      FinanceErrorCode.watchlistNameRequired => l.finErrWatchlistNameRequired,
      FinanceErrorCode.targetPriceMustBePositive => l.finErrTargetPriceMustBePositive,
      FinanceErrorCode.assetAlreadyInWatchlist => l.finErrAssetAlreadyInWatchlist,
      FinanceErrorCode.thesisTitleRequired => l.finErrThesisTitleRequired,
      FinanceErrorCode.thesisNotFound => l.finErrThesisNotFound,
      FinanceErrorCode.attachmentFileNotFound => l.finErrAttachmentFileNotFound,
      FinanceErrorCode.attachmentFileRemovalFailed => l.finErrAttachmentFileRemovalFailed,
      FinanceErrorCode.transferNotFound => l.finErrTransferCostNotRecognized,
      FinanceErrorCode.transferCostNotRecognized => l.finErrTransferCostNotRecognized,
    };

/// O texto do erro para o usuário. Erro de Finanças vira a frase do `.arb` pelo código;
/// qualquer outro mostra a própria mensagem (erro de programador, como já era).
String financeErrorText(AppLocalizations l, Object error) => switch (error) {
  FinanceArgumentError(:final code, :final args) => _financeCodeText(l, code, args),
  FinanceStateError(:final code, :final args) => _financeCodeText(l, code, args),
  StateError(:final message) => message,
  _ => '$error',
};

String transactionTypeName(AppLocalizations l, GeneralTransactionType type) => switch (type) {
  GeneralTransactionType.receita => l.txTypeReceita,
  GeneralTransactionType.despesa => l.txTypeDespesa,
  GeneralTransactionType.transferenciaSaida => l.txTypeTransferenciaSaida,
  GeneralTransactionType.transferenciaEntrada => l.txTypeTransferenciaEntrada,
  GeneralTransactionType.parcelaDivida => l.txTypeParcelaDivida,
  GeneralTransactionType.emprestimoConcedido => l.txTypeEmprestimoConcedido,
  GeneralTransactionType.recebimentoEmprestimo => l.txTypeRecebimentoEmprestimo,
};

/// A frase de um lançamento gerado por dívida ou empréstimo, no idioma da tela. Parcela sem
/// número ou total (vínculo incompleto) mostra só o nome, em vez de imprimir "null".
String generatedTxText(AppLocalizations l, GeneratedTxInfo info) => switch (info.kind) {
  GeneratedTxKind.installment =>
    info.installmentNumber == null || info.installmentTotal == null
        ? info.name
        : l.genTxInstallment(info.name, info.installmentNumber!, info.installmentTotal!),
  GeneratedTxKind.loanGranted => l.genTxLoanGranted(info.name),
  GeneratedTxKind.loanRepayment => l.genTxLoanRepayment(info.name),
};

String amortizationName(AppLocalizations l, AmortizationSystem system) => switch (system) {
  AmortizationSystem.price => l.amortizationPrice,
  AmortizationSystem.sac => l.amortizationSac,
};

/// Nome da moeda no idioma da tela, ou o próprio código se não for do catálogo.
String currencyName(AppLocalizations l, String code) => switch (code) {
  'USD' => l.currencyUsd,
  'EUR' => l.currencyEur,
  'GBP' => l.currencyGbp,
  'JPY' => l.currencyJpy,
  'CHF' => l.currencyChf,
  'CAD' => l.currencyCad,
  'AUD' => l.currencyAud,
  'NZD' => l.currencyNzd,
  'CNY' => l.currencyCny,
  'BRL' => l.currencyBrl,
  'ARS' => l.currencyArs,
  'UYU' => l.currencyUyu,
  'PYG' => l.currencyPyg,
  'CLP' => l.currencyClp,
  'COP' => l.currencyCop,
  'PEN' => l.currencyPen,
  'MXN' => l.currencyMxn,
  _ => code,
};

/// Valor que vai sair com duas casas sem o "-0,00" de um resíduo de ponto flutuante (-1e-13).
double noNegativeZero(double value) => value.abs() < 0.005 ? 0 : value;

/// Frase do spread de uma transferência entre moedas: "estimado" quando rendeu menos que a
/// referência, "melhor" quando rendeu mais. `currency` é a da conta de origem. O mesmo texto no
/// diálogo e na lista.
String transferSpreadText(AppLocalizations l, TransferSpread spread, String currency) =>
    spread.percent >= 0
    ? l.finSpreadEstimated(
        formatFixed(noNegativeZero(spread.percent), 2, locale: l.localeName),
        formatFixed(noNegativeZero(spread.amount), 2, locale: l.localeName),
        currency,
      )
    : l.finSpreadBetter(
        formatFixed(noNegativeZero(-spread.percent), 2, locale: l.localeName),
        formatFixed(noNegativeZero(-spread.amount), 2, locale: l.localeName),
        currency,
      );
