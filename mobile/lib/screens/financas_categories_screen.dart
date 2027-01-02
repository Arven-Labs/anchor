import 'package:material_ui/material_ui.dart';

import '../domain/general_finance.dart';
import '../domain/money_format.dart';
import '../domain/number_locale.dart';
import '../l10n/app_localizations.dart';
import '../l10n/finance_labels.dart';
import '../models/bank_account.dart';
import '../models/general_transaction_category.dart';
import '../services/general_finance_repository.dart';

/// Categorias de despesa com o limite mensal opcional e o gasto do mês, na
/// moeda base (o limite é nessa moeda, como no desktop). O câmbio vem pronto
/// da tela de Finanças: aqui não há rede.
class FinancasCategoriesScreen extends StatefulWidget {
  final String base;
  final Map<String, double> ratesToBrl;
  final List<BankAccount> accounts;

  /// "Hoje" injetável para o mês do gasto; o padrão é o relógio.
  final DateTime? now;

  const FinancasCategoriesScreen({
    super.key,
    required this.base,
    required this.ratesToBrl,
    required this.accounts,
    this.now,
  });

  @override
  State<FinancasCategoriesScreen> createState() =>
      _FinancasCategoriesScreenState();
}

class _FinancasCategoriesScreenState extends State<FinancasCategoriesScreen> {
  final _repository = GeneralFinanceRepository();

  bool _loading = true;
  List<GeneralTransactionCategory> _categories = [];
  final Map<int, ({double spent, int missingFx})> _spent = {};

  @override
  void initState() {
    super.initState();
    _load();
  }

  Future<void> _load() async {
    final categories = await _repository.listCategories();
    final transactions = await _repository.listTransactions();
    final month = toIsoDay(widget.now ?? DateTime.now()).substring(0, 7);
    final currencies = {for (final a in widget.accounts) a.id!: a.currency};
    final spent = {
      for (final c in categories)
        c.id!: spentThisMonth(
          transactions,
          categoryId: c.id!,
          monthPrefix: month,
          accountCurrency: currencies,
          base: widget.base,
          ratesToBrl: widget.ratesToBrl,
        ),
    };
    if (!mounted) return;
    setState(() {
      _categories = categories;
      _spent
        ..clear()
        ..addAll(spent);
      _loading = false;
    });
  }

  Future<void> _edit([GeneralTransactionCategory? existing]) async {
    final l = AppLocalizations.of(context);
    Future<String?>? inFlight;
    await showDialog<bool>(
      context: context,
      builder: (context) => _CategoryDialog(
        existing: existing,
        base: widget.base,
        locale: l.localeName,
        // Valida e grava; devolve o texto da recusa (o diálogo fica aberto) ou null (fecha).
        onSave: (nome, limitText) => inFlight = _save(l, existing, nome, limitText),
      ),
    );
    // O diálogo pode ter sido fechado (Cancelar, toque fora, voltar) com a gravação ainda em voo:
    // espera ela terminar antes de recarregar, senão a lista fica sem a categoria que foi gravada.
    try {
      await inFlight;
    } catch (_) {
      // uma exceção que não seja ArgumentError subiu pelo `_submit` do diálogo; aqui só importa
      // a gravação ter terminado
    }
    if (!mounted) return;
    await _load();
  }

  /// Valida e grava a categoria. Devolve o texto da recusa, ou `null` se gravou.
  Future<String?> _save(
    AppLocalizations l,
    GeneralTransactionCategory? existing,
    String nome,
    String limitText,
  ) async {
    final limit = limitText.isEmpty ? null : parseAmount(limitText);
    if (nome.isEmpty || (limitText.isNotEmpty && limit == null)) return l.catInvalid;
    final category = GeneralTransactionCategory(
      id: existing?.id,
      nome: nome,
      limiteMensal: limit,
      createdAt: existing?.createdAt ?? DateTime.now(),
    );
    try {
      if (existing == null) {
        await _repository.insertCategory(category);
      } else {
        await _repository.updateCategory(category);
      }
    } on ArgumentError catch (e) {
      return financeErrorText(l, e);
    }
    return null;
  }

  Future<void> _delete(GeneralTransactionCategory category) async {
    final l = AppLocalizations.of(context);
    final confirmed = await showDialog<bool>(
      context: context,
      builder: (context) => AlertDialog(
        title: Text(l.finDeleteTitle(category.nome)),
        content: Text(l.catDeleteBody),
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
    await _repository.deleteCategory(category.id!);
    await _load();
  }

  @override
  Widget build(BuildContext context) {
    final l = AppLocalizations.of(context);
    return Scaffold(
      appBar: AppBar(title: Text(l.catTitle)),
      floatingActionButton: FloatingActionButton.extended(
        onPressed: () => _edit(),
        icon: const Icon(Icons.add),
        label: Text(l.catFab),
      ),
      body: _loading
          ? const Center(child: CircularProgressIndicator())
          : _categories.isEmpty
          ? Center(child: Text(l.catEmpty))
          : ListView(
              padding: const EdgeInsets.all(16),
              children: [for (final c in _categories) _categoryCard(c)],
            ),
    );
  }

  Widget _categoryCard(GeneralTransactionCategory category) {
    final l = AppLocalizations.of(context);
    final textTheme = Theme.of(context).textTheme;
    final spent = _spent[category.id] ?? (spent: 0.0, missingFx: 0);
    final limit = category.limiteMensal;
    final over = limit != null && spent.spent > limit;
    final missingNote = spent.missingFx == 0 ? null : l.catMissingFx(spent.missingFx);
    String money(double value) => formatMoney(value, widget.base, locale: l.localeName);
    return Card(
      margin: const EdgeInsets.only(bottom: 8),
      child: Padding(
        padding: const EdgeInsets.fromLTRB(16, 12, 4, 12),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Row(
              children: [
                Expanded(
                  child: Text(category.nome, style: textTheme.titleSmall),
                ),
                PopupMenuButton<String>(
                  onSelected: (action) =>
                      action == 'edit' ? _edit(category) : _delete(category),
                  itemBuilder: (_) => [
                    PopupMenuItem(value: 'edit', child: Text(l.actionEdit)),
                    PopupMenuItem(value: 'delete', child: Text(l.actionDelete)),
                  ],
                ),
              ],
            ),
            Padding(
              padding: const EdgeInsets.only(right: 12),
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  Text(
                    limit == null
                        ? l.catSpentMonth(money(spent.spent))
                        : l.catSpentOfLimit(money(spent.spent), money(limit)),
                    key: Key('financas-category-spent-${category.id}'),
                  ),
                  if (limit != null) ...[
                    const SizedBox(height: 6),
                    LinearProgressIndicator(
                      key: Key('financas-category-bar-${category.id}'),
                      value: (spent.spent / limit).clamp(0.0, 1.0),
                      color: over ? Theme.of(context).colorScheme.error : null,
                    ),
                    if (over)
                      Padding(
                        padding: const EdgeInsets.only(top: 4),
                        child: Text(
                          l.catOver(money(spent.spent - limit)),
                          key: Key('financas-category-over-${category.id}'),
                          style: textTheme.bodySmall?.copyWith(
                            color: Theme.of(context).colorScheme.error,
                          ),
                        ),
                      ),
                  ],
                  if (missingNote != null)
                    Padding(
                      padding: const EdgeInsets.only(top: 4),
                      child: Text(missingNote, style: textTheme.bodySmall),
                    ),
                ],
              ),
            ),
          ],
        ),
      ),
    );
  }
}

/// Diálogo de criar ou editar categoria. Dono dos controllers (descartados no `dispose`, depois da
/// animação de saída). O Salvar só fecha o diálogo quando [onSave] devolve `null`: uma recusa
/// aparece dentro dele e mantém o que a pessoa digitou. O Cancelar nunca é desabilitado (e o toque
/// fora e o voltar também fecham, mesmo com a gravação em voo; ver `_edit`); só o Salvar fica
/// desabilitado, enquanto grava.
class _CategoryDialog extends StatefulWidget {
  final GeneralTransactionCategory? existing;
  final String base;
  final String locale;

  /// Devolve o texto da recusa, ou `null` se gravou.
  final Future<String?> Function(String nome, String limitText) onSave;

  const _CategoryDialog({
    required this.existing,
    required this.base,
    required this.locale,
    required this.onSave,
  });

  @override
  State<_CategoryDialog> createState() => _CategoryDialogState();
}

class _CategoryDialogState extends State<_CategoryDialog> {
  late final TextEditingController _nome = TextEditingController(text: widget.existing?.nome);
  late final TextEditingController _limit = TextEditingController(
    text: widget.existing?.limiteMensal == null
        ? null
        : withDecimalSeparator(widget.existing!.limiteMensal.toString(), widget.locale),
  );
  String? _error;
  bool _saving = false;
  final _errorAnchor = GlobalKey();

  @override
  void dispose() {
    _nome.dispose();
    _limit.dispose();
    super.dispose();
  }

  Future<void> _submit() async {
    setState(() {
      _saving = true;
      _error = null;
    });
    String? error;
    try {
      error = await widget.onSave(_nome.text.trim(), _limit.text.trim());
    } finally {
      if (mounted) setState(() => _saving = false);
    }
    if (!mounted) return;
    if (error == null) {
      // O diálogo pode já ter sido fechado (Cancelar, toque fora) e estar animando a saída com o
      // `State` ainda montado: um 2º `pop` fecharia a tela de baixo (P30, 2ª leitura I-A).
      if (ModalRoute.of(context)?.isActive ?? false) Navigator.of(context).pop(true);
    } else {
      setState(() => _error = error);
      // Com o teclado aberto a recusa nasce no fim do conteúdo, fora da vista: rola até ela.
      WidgetsBinding.instance.addPostFrameCallback((_) {
        final anchor = _errorAnchor.currentContext;
        if (anchor != null) Scrollable.ensureVisible(anchor);
      });
    }
  }

  @override
  Widget build(BuildContext context) {
    final l = AppLocalizations.of(context);
    return AlertDialog(
      scrollable: true,
      title: Text(widget.existing == null ? l.catNew : l.catEdit),
      content: Column(
        mainAxisSize: MainAxisSize.min,
        children: [
          TextField(
            controller: _nome,
            decoration: InputDecoration(
              labelText: l.finFieldName,
              hintText: l.catNameHint,
            ),
          ),
          const SizedBox(height: 12),
          TextField(
            controller: _limit,
            keyboardType: const TextInputType.numberWithOptions(decimal: true),
            decoration: InputDecoration(
              labelText: l.catMonthlyLimit(widget.base),
              helperText: l.catNoLimitHelp,
            ),
          ),
          if (_error != null) ...[
            const SizedBox(height: 12),
            KeyedSubtree(
              key: _errorAnchor,
              child: Text(
                _error!,
                key: const Key('financas-category-error'),
                style: TextStyle(color: Theme.of(context).colorScheme.error),
              ),
            ),
          ],
        ],
      ),
      actions: [
        TextButton(
          onPressed: () => Navigator.of(context).pop(false),
          child: Text(l.actionCancel),
        ),
        FilledButton(
          onPressed: _saving ? null : _submit,
          child: Text(l.actionSave),
        ),
      ],
    );
  }
}
