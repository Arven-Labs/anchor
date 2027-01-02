import 'package:material_ui/material_ui.dart';

import '../domain/finance_error.dart';
import '../domain/general_finance.dart';
import '../domain/generated_tx_info.dart';
import '../domain/money_format.dart';
import '../domain/number_locale.dart' show withDecimalSeparator;
import '../domain/transfer_spread.dart';
import '../l10n/app_localizations.dart';
import '../l10n/finance_labels.dart';
import '../models/bank_account.dart';
import '../models/general_transaction.dart';
import '../models/general_transaction_category.dart';
import '../services/general_finance_repository.dart';

/// Lançamentos de uma conta: lista do mais novo ao mais antigo, receita e
/// despesa à mão, exclusão. O saldo no topo ignora lançamento de data futura
/// (mesma regra do desktop).
class FinancasTransactionsScreen extends StatefulWidget {
  final BankAccount account;

  const FinancasTransactionsScreen({super.key, required this.account});

  @override
  State<FinancasTransactionsScreen> createState() =>
      _FinancasTransactionsScreenState();
}

class _FinancasTransactionsScreenState
    extends State<FinancasTransactionsScreen> {
  final _repository = GeneralFinanceRepository();

  bool _loading = true;
  List<GeneralTransaction> _transactions = [];
  List<GeneralTransactionCategory> _categories = [];
  Map<int, GeneratedTxInfo> _generated = {};
  Map<int, ({TransferSpread spread, String currency})> _spreads = {};

  BankAccount get _account => widget.account;

  /// A observação do lançamento: a que o usuário digitou (ou a gravada antes do ADR 0001) tem
  /// prioridade; sem ela, a frase derivada da dívida ou do empréstimo que o gerou.
  String? _noteText(AppLocalizations l, GeneralTransaction tx) {
    if (tx.notes != null) return tx.notes;
    final info = _generated[tx.id];
    return info == null ? null : generatedTxText(l, info);
  }

  String? _categoryName(int? id) {
    for (final c in _categories) {
      if (c.id == id) return c.nome;
    }
    return null;
  }

  @override
  void initState() {
    super.initState();
    _load();
  }

  Future<void> _load() async {
    final transactions = await _repository.listTransactions(
      accountId: _account.id,
    );
    final categories = await _repository.listCategories();
    final generated = await _repository.generatedTransactionInfo();
    final spreads = await _repository.transferSpreads(accountId: _account.id);
    if (!mounted) return;
    setState(() {
      _transactions = transactions;
      _categories = categories;
      _generated = generated;
      _spreads = spreads;
      _loading = false;
    });
  }

  double get _balance =>
      computeBalances(_transactions, toIsoDay(DateTime.now()))[_account.id] ??
      0;

  Future<void> _add() async {
    final l = AppLocalizations.of(context);
    final valorController = TextEditingController();
    final notesController = TextEditingController();
    var type = GeneralTransactionType.despesa;
    int? categoryId;
    var date = DateTime.now();

    final saved = await showDialog<bool>(
      context: context,
      builder: (context) => StatefulBuilder(
        builder: (context, setDialogState) => AlertDialog(
          scrollable: true,
          title: Text(l.txNewTitle),
          content: Column(
            mainAxisSize: MainAxisSize.min,
            children: [
              SegmentedButton<GeneralTransactionType>(
                segments: [
                  for (final t in GeneralTransactionType.manual)
                    ButtonSegment(value: t, label: Text(transactionTypeName(l, t))),
                ],
                selected: {type},
                onSelectionChanged: (selection) =>
                    setDialogState(() => type = selection.first),
              ),
              if (type == GeneralTransactionType.despesa &&
                  _categories.isNotEmpty) ...[
                const SizedBox(height: 12),
                DropdownButtonFormField<int?>(
                  key: const Key('financas-tx-category'),
                  isExpanded: true,
                  initialValue: categoryId,
                  decoration: InputDecoration(labelText: l.txCategory),
                  items: [
                    DropdownMenuItem(
                      value: null,
                      child: Text(l.txNoCategory),
                    ),
                    for (final c in _categories)
                      DropdownMenuItem(value: c.id, child: Text(c.nome)),
                  ],
                  onChanged: (value) =>
                      setDialogState(() => categoryId = value),
                ),
              ],
              const SizedBox(height: 12),
              TextField(
                controller: valorController,
                keyboardType: const TextInputType.numberWithOptions(
                  decimal: true,
                ),
                decoration: InputDecoration(
                  labelText: l.finAmount(_account.currency),
                ),
              ),
              const SizedBox(height: 12),
              OutlinedButton.icon(
                icon: const Icon(Icons.calendar_today_outlined),
                label: Text(formatReadingDate(toIsoDay(date), locale: l.localeName)),
                onPressed: () async {
                  final picked = await showDatePicker(
                    context: context,
                    initialDate: date,
                    firstDate: DateTime(2000),
                    lastDate: DateTime(2100),
                  );
                  if (picked != null) setDialogState(() => date = picked);
                },
              ),
              const SizedBox(height: 12),
              TextField(
                controller: notesController,
                decoration: InputDecoration(labelText: l.finNotes),
              ),
            ],
          ),
          actions: [
            TextButton(
              onPressed: () => Navigator.of(context).pop(false),
              child: Text(l.actionCancel),
            ),
            FilledButton(
              onPressed: () => Navigator.of(context).pop(true),
              child: Text(l.actionSave),
            ),
          ],
        ),
      ),
    );

    final valor = parseAmount(valorController.text);
    final notes = notesController.text.trim();
    valorController.dispose();
    notesController.dispose();
    if (saved != true || !mounted) return;

    final messenger = ScaffoldMessenger.of(context);
    if (valor == null) {
      messenger.showSnackBar(
        SnackBar(content: Text(l.txAmountRequired)),
      );
      return;
    }
    await _repository.insertTransaction(
      GeneralTransaction(
        bankAccountId: _account.id!,
        type: type,
        categoryId: type == GeneralTransactionType.despesa ? categoryId : null,
        valor: valor,
        date: toIsoDay(date),
        notes: notes.isEmpty ? null : notes,
        createdAt: DateTime.now(),
      ),
    );
    await _load();
  }

  /// Custo de transferência: despesa com `transfer_id` (ADR 0008).
  static bool _isTransferCost(GeneralTransaction tx) =>
      tx.transferId != null && tx.type == GeneralTransactionType.despesa;

  Future<void> _delete(GeneralTransaction tx) async {
    final l = AppLocalizations.of(context);
    // `deleteTransaction` apaga todas as linhas com o `transfer_id`: apagar uma perna leva a outra
    // perna e os custos. A linha de custo não tem o botão (ver `_isTransferCost`).
    final transferWarning = tx.transferId == null ? '' : '\n${l.txDeleteTransferLeg}';
    final confirmed = await showDialog<bool>(
      context: context,
      builder: (context) => AlertDialog(
        title: Text(l.txDeleteTitle),
        content: Text(
          l.txDeleteBody(
                transactionTypeName(l, tx.type),
                formatMoney(tx.valor, _account.currency, locale: l.localeName),
                formatReadingDate(tx.date, locale: l.localeName),
              ) +
              transferWarning,
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.of(context).pop(false),
            child: Text(l.actionCancel),
          ),
          FilledButton(
            onPressed: () => Navigator.of(context).pop(true),
            child: Text(l.actionDelete),
          ),
        ],
      ),
    );
    if (confirmed != true) return;
    await _repository.deleteTransaction(tx.id!);
    await _load();
  }

  /// O valor do custo no campo do diálogo: sem o ".0" que o usuário não digitou (7, não 7.0) e sem
  /// arredondar (a edição não muda o valor de um custo que o usuário não tocou).
  String _costAmountText(double valor, String locale) {
    final text = valor.toString();
    return withDecimalSeparator(text.endsWith('.0') ? text.substring(0, text.length - 2) : text, locale);
  }

  /// Edita os custos de uma transferência (ADR 0008): o diálogo abre com os custos que ela já tem
  /// e o salvar substitui o conjunto inteiro; remover todos os custos grava a lista vazia. As
  /// pernas não se editam. [out] é a perna de saída, na conta de origem, onde os custos também
  /// estão. O tipo vem do nome da categoria (Fees é tarifa, Taxes é IOF): se algum custo está fora
  /// de Taxes e Fees (categoria renomeada ou apagada), o diálogo nem abre e a frase do erro sai na
  /// hora. Com a lista de categorias desta tela velha, o diálogo abre e a recusa vem no salvar,
  /// do repositório.
  Future<void> _editCosts(GeneralTransaction out) async {
    final l = AppLocalizations.of(context);
    final messenger = ScaffoldMessenger.of(context);
    final current = [
      for (final t in _transactions)
        if (t.transferId == out.id && t.type == GeneralTransactionType.despesa) t,
    ]..sort((a, b) => a.id!.compareTo(b.id!));
    // A recusa do repositório (`updateTransferCosts`) só vem no salvar; aqui ela vem antes de abrir,
    // com a mesma frase. O repositório continua a autoridade (a lista desta tela pode estar velha).
    final unrecognized = current.any(
      (t) =>
          _categoryName(t.categoryId) != GeneralFinanceRepository.taxesCategoryName &&
          _categoryName(t.categoryId) != GeneralFinanceRepository.feesCategoryName,
    );
    if (unrecognized) {
      messenger.showSnackBar(
        SnackBar(content: Text(financeErrorText(l, FinanceStateError(FinanceErrorCode.transferCostNotRecognized)))),
      );
      return;
    }
    final kinds = [
      for (final t in current)
        _categoryName(t.categoryId) == GeneralFinanceRepository.feesCategoryName
            ? TransferCostKind.fee
            : TransferCostKind.iof,
    ];
    final controllers = [
      for (final t in current) TextEditingController(text: _costAmountText(t.valor, l.localeName)),
    ];

    final saved = await showDialog<bool>(
      context: context,
      builder: (context) => StatefulBuilder(
        builder: (context, setDialogState) => AlertDialog(
          title: Text(l.txEditCostsTitle),
          content: SingleChildScrollView(
            child: Column(
              mainAxisSize: MainAxisSize.min,
              children: [
                Align(
                  alignment: Alignment.centerLeft,
                  child: Text(
                    l.finCostsHeader(_account.currency),
                    style: Theme.of(context).textTheme.labelLarge,
                  ),
                ),
                for (var i = 0; i < kinds.length; i++)
                  Row(
                    children: [
                      DropdownButton<TransferCostKind>(
                        key: Key('financas-edit-cost-kind-$i'),
                        value: kinds[i],
                        items: [
                          DropdownMenuItem(value: TransferCostKind.iof, child: Text(l.finCostIof)),
                          DropdownMenuItem(value: TransferCostKind.fee, child: Text(l.finCostFee)),
                        ],
                        onChanged: (value) => setDialogState(() => kinds[i] = value ?? kinds[i]),
                      ),
                      const SizedBox(width: 8),
                      Expanded(
                        child: TextField(
                          key: Key('financas-edit-cost-valor-$i'),
                          controller: controllers[i],
                          keyboardType: const TextInputType.numberWithOptions(decimal: true),
                          onChanged: (_) => setDialogState(() {}),
                          decoration: InputDecoration(labelText: l.finAmount(_account.currency)),
                        ),
                      ),
                      IconButton(
                        key: Key('financas-edit-cost-remove-$i'),
                        tooltip: l.finCostRemove,
                        icon: const Icon(Icons.close),
                        // Sem `dispose()`: o diálogo ainda pode redesenhar o campo na saída.
                        onPressed: () => setDialogState(() {
                          kinds.removeAt(i);
                          controllers.removeAt(i);
                        }),
                      ),
                    ],
                  ),
                Align(
                  alignment: Alignment.centerLeft,
                  child: TextButton.icon(
                    key: const Key('financas-edit-cost-add'),
                    icon: const Icon(Icons.add),
                    label: Text(l.finCostAdd),
                    onPressed: () => setDialogState(() {
                      kinds.add(TransferCostKind.iof);
                      controllers.add(TextEditingController());
                    }),
                  ),
                ),
              ],
            ),
          ),
          actions: [
            TextButton(
              onPressed: () => Navigator.of(context).pop(false),
              child: Text(l.actionCancel),
            ),
            FilledButton(
              // Custo sem valor válido bloqueia o botão (como no diálogo de transferir).
              onPressed: controllers.every((c) => parseAmount(c.text) != null)
                  ? () => Navigator.of(context).pop(true)
                  : null,
              child: Text(l.actionSave),
            ),
          ],
        ),
      ),
    );
    if (saved != true || !mounted) return;

    try {
      await _repository.updateTransferCosts(out.id!, [
        for (var i = 0; i < kinds.length; i++) TransferCost(kinds[i], parseAmount(controllers[i].text)!),
      ]);
    } on Object catch (e) {
      messenger.showSnackBar(SnackBar(content: Text(financeErrorText(l, e))));
      return;
    }
    await _load();
  }

  @override
  Widget build(BuildContext context) {
    final l = AppLocalizations.of(context);
    final today = toIsoDay(DateTime.now());
    return Scaffold(
      appBar: AppBar(title: Text(_account.label)),
      floatingActionButton: FloatingActionButton.extended(
        onPressed: _add,
        icon: const Icon(Icons.add),
        label: Text(l.txFab),
      ),
      body: _loading
          ? const Center(child: CircularProgressIndicator())
          : Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                Padding(
                  padding: const EdgeInsets.all(16),
                  child: Column(
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: [
                      Text(
                        l.txBalance,
                        style: Theme.of(context).textTheme.bodySmall,
                      ),
                      Text(
                        formatMoney(_balance, _account.currency, locale: l.localeName),
                        key: const Key('financas-account-balance'),
                        style: Theme.of(context).textTheme.headlineSmall,
                      ),
                    ],
                  ),
                ),
                Expanded(
                  child: _transactions.isEmpty
                      ? Center(child: Text(l.txEmpty))
                      : ListView.builder(
                          itemCount: _transactions.length,
                          itemBuilder: (context, index) {
                            final tx = _transactions[index];
                            final future = tx.date.compareTo(today) > 0;
                            final signed = signedValor(tx.type, tx.valor);
                            final note = _noteText(l, tx);
                            final spread = _spreads[tx.id];
                            final spreadText = spread == null
                                ? null
                                : transferSpreadText(l, spread.spread, spread.currency);
                            return Card(
                              margin: const EdgeInsets.fromLTRB(16, 0, 16, 8),
                              child: ListTile(
                                title: Text(
                                  formatMoney(signed, _account.currency, locale: l.localeName),
                                ),
                                subtitle: Text(
                                  [
                                    [
                                      transactionTypeName(l, tx.type),
                                      ?_categoryName(tx.categoryId),
                                      formatReadingDate(tx.date, locale: l.localeName),
                                    ].join(' · '),
                                    if (future) l.txFuture,
                                    ?spreadText,
                                    ?note,
                                  ].join('\n'),
                                ),
                                isThreeLine: future || spreadText != null || note != null,
                                // Parcela de dívida e lançamento de empréstimo
                                // saem junto com o cadastro que os gerou.
                                trailing: tx.type.isGenerated
                                    ? null
                                    : Row(
                                        mainAxisSize: MainAxisSize.min,
                                        children: [
                                          // Só a perna de saída: os custos estão na conta de origem
                                          // e o id da transferência é o dela (ADR 0008).
                                          if (tx.type == GeneralTransactionType.transferenciaSaida)
                                            IconButton(
                                              key: Key('financas-tx-edit-costs-${tx.id}'),
                                              tooltip: l.txEditCosts,
                                              icon: const Icon(Icons.edit_outlined),
                                              onPressed: () => _editCosts(tx),
                                            ),
                                          // Apagar um custo apagaria a transferência inteira: os
                                          // custos se mexem pelo lápis da perna de saída.
                                          if (!_isTransferCost(tx))
                                            IconButton(
                                              icon: const Icon(Icons.delete_outline),
                                              onPressed: () => _delete(tx),
                                            ),
                                        ],
                                      ),
                              ),
                            );
                          },
                        ),
                ),
              ],
            ),
    );
  }
}
