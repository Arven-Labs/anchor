import 'package:material_ui/material_ui.dart';

import '../domain/fx_history.dart';
import '../domain/general_finance.dart';
import '../domain/home_layout.dart';
import '../domain/home_summary.dart';
import '../domain/money_format.dart';
import '../domain/number_locale.dart';
import '../domain/profitability.dart';
import '../domain/twr.dart';
import '../l10n/app_localizations.dart';
import '../l10n/home_labels.dart';
import '../l10n/language_settings.dart';
import 'settings_screen.dart';
import '../services/general_finance_repository.dart';
import '../services/home_layout_repository.dart';
import '../services/live_positions.dart';
import '../services/net_worth_loader.dart';
import '../services/portfolio_repository.dart';
import '../services/profitability_repository.dart';
import '../services/quote_dispatcher.dart';
import '../services/yahoo_quote_service.dart';

/// "+BRL 70,00" (pt) / "+BRL 70.00" (en): o lucro com sinal, na moeda base. Valor não finito
/// sai sem sinal ("BRL —"): o `formatMoney` já não afirma número, e um "+" ou "-" afirmaria.
@visibleForTesting
String homeProfitAmountLabel(double profit, String base, {required String locale}) => profit.isFinite
    ? '${profit >= 0 ? '+' : '-'}${formatMoney(profit.abs(), base, locale: locale)}'
    : formatMoney(profit, base, locale: locale);

/// "+23,3%" (pt) / "+23.3%" (en): o lucro sobre o custo, com sinal. Valor não finito sai só "—":
/// um sinal ou "Infinity"/"NaN" afirmaria um número que não existe.
@visibleForTesting
String homeProfitPercentLabel(double percent, {required String locale}) => percent.isFinite
    ? '${percent >= 0 ? '+' : '-'}${formatFixed(percent.abs(), 1, locale: locale)}%'
    : '—';

/// Cor do lucro: verde ganho, vermelho perda, sem cor sem lucro ou com lucro não finito
/// (a cor afirmaria ganho ou perda que não se mede).
@visibleForTesting
Color? homeProfitColor(double? profit, ColorScheme scheme) =>
    profit == null || !profit.isFinite ? null : (profit >= 0 ? scheme.primary : scheme.error);

const _allocationColors = [
  Color(0xFF4ADE80),
  Color(0xFF60A5FA),
  Color(0xFFFBBF24),
  Color(0xFFF472B6),
  Color(0xFFA78BFA),
  Color(0xFF2DD4BF),
  Color(0xFFFB923C),
  Color(0xFF94A3B8),
];

/// Pela posição na lista ordenada, não pela classe: com 15 classes e 8 cores, a cor
/// por classe repetiria (cripto e ação BR saíam do mesmo verde).
Color _colorAt(int rank) => _allocationColors[rank % _allocationColors.length];

/// O valor grande do card numa linha só: na meia largura "BRL 28.860,00" quebrava em
/// duas linhas, então ele encolhe para caber em vez de quebrar.
Widget _bigNumber(Text text) => FittedBox(
  fit: BoxFit.scaleDown,
  alignment: Alignment.centerLeft,
  child: text,
);

/// Aba Início: cards-resumo da carteira e do patrimônio na moeda base, que o dono
/// reordena, esconde e alterna entre meia e cheia largura (modo Personalizar). O
/// layout é por aparelho, como todo o resto do mobile. Os 4 widgets usam só dados que
/// o celular já tem; favoritos e carteiras múltiplas do desktop ficam de fora. O card de
/// rentabilidade (TWR) lê só o histórico de preços já gravado, sem atualizá-lo na rede
/// (a tela de Rentabilidade, no Portfolio, é quem faz isso).
class HomeScreen extends StatefulWidget {
  /// Série da moeda em reais; o padrão é o Yahoo com o fallback de inverso e de
  /// pernas via dólar. Injetável para teste, sem rede.
  final Future<FxHistory> Function(String currency)? fetchFx;

  /// Posições com preço atual; o padrão lê a carteira e cota na rede.
  final Future<List<LivePositionRow>> Function()? loadPositions;

  /// Rentabilidade (TWR) para o card; o padrão é `ProfitabilityRepository.compute()`.
  /// Injetável para teste, sem rede.
  final Future<ProfitabilityResult> Function()? loadProfitability;

  const HomeScreen({
    super.key,
    this.fetchFx,
    this.loadPositions,
    this.loadProfitability,
  });

  @override
  State<HomeScreen> createState() => _HomeScreenState();
}

class _HomeScreenState extends State<HomeScreen> {
  final _layoutRepository = HomeLayoutRepository();
  final _finance = GeneralFinanceRepository();
  final _portfolio = PortfolioRepository();
  final _dispatcher = QuoteDispatcher();
  final _yahoo = YahooQuoteService();

  List<HomeWidgetConfig> _layout = defaultHomeLayout();

  /// Rascunho do modo Personalizar; `null` fora dele. Só vira [_layout] ao salvar.
  List<HomeWidgetConfig>? _draft;

  bool _loading = true;
  Object? _error;
  HomeSummary? _summary;
  NetWorth? _netWorth;
  Set<String> _fxFailed = {};
  int _run = 0;

  /// A rentabilidade carrega à parte do resto: uma falha dela (câmbio, histórico de
  /// preços) vira traço no próprio card e não esconde os outros.
  bool _twrLoading = true;
  ProfitabilityResult? _twr;
  int _twrRun = 0;

  @override
  void initState() {
    super.initState();
    _loadLayout();
    _loadData();
    _loadTwr();
  }

  Future<void> _loadTwr() async {
    final run = ++_twrRun;
    setState(() => _twrLoading = true);
    ProfitabilityResult? result;
    try {
      result = await (widget.loadProfitability ??
          ProfitabilityRepository().compute)();
    } catch (_) {
      result = null;
    }
    if (!mounted || run != _twrRun) return;
    setState(() {
      _twr = result;
      _twrLoading = false;
    });
  }

  Future<void> _refresh() => Future.wait([_loadData(), _loadTwr()]);

  Future<void> _loadLayout() async {
    final layout = await _layoutRepository.load();
    if (!mounted) return;
    setState(() => _layout = layout);
  }

  Future<void> _loadData() async {
    final run = ++_run;
    setState(() {
      _loading = true;
      _error = null;
    });
    try {
      final base = await _finance.getBaseCurrency();
      final accounts = await _finance.listAccounts();
      final transactions = await _finance.listTransactions();
      final balances = computeBalances(transactions, toIsoDay(DateTime.now()));
      final rows = await (widget.loadPositions ?? _livePositions)();
      final net = await loadNetWorth(
        repository: _finance,
        accounts: accounts,
        balances: balances,
        base: base,
        rows: rows,
        fetchFx: widget.fetchFx ?? _fetchFx,
      );
      final summary = computeHomeSummary(rows, base, net.ratesToBrl);
      // Um refresh no meio deixa esta rodada velha.
      if (!mounted || run != _run) return;
      setState(() {
        _summary = summary;
        _netWorth = net.netWorth;
        _fxFailed = net.fxFailed;
        _loading = false;
      });
    } catch (e) {
      if (!mounted || run != _run) return;
      setState(() {
        _error = e;
        _loading = false;
      });
    }
  }

  Future<List<LivePositionRow>> _livePositions() async => loadLivePositions(
    await _portfolio.getPositions(),
    repository: _portfolio,
    dispatcher: _dispatcher,
  );

  Future<FxHistory> _fetchFx(String currency) =>
      _yahoo.fetchFxHistoryWithFallback(
        from: DateTime.now().subtract(const Duration(days: 7)),
        currency: currency,
      );

  Future<void> _saveDraft() async {
    final draft = _draft;
    if (draft == null) return;
    final messenger = ScaffoldMessenger.of(context);
    final l = AppLocalizations.of(context);
    try {
      await _layoutRepository.save(draft);
    } catch (e) {
      messenger.showSnackBar(
        SnackBar(content: Text(l.homeSaveFailed('$e'))),
      );
      return;
    }
    if (!mounted) return;
    setState(() {
      _layout = draft;
      _draft = null;
    });
  }

  void _updateDraft(int index, HomeWidgetConfig Function(HomeWidgetConfig) f) {
    final draft = [..._draft!];
    draft[index] = f(draft[index]);
    setState(() => _draft = draft);
  }

  @override
  Widget build(BuildContext context) {
    final l = AppLocalizations.of(context);
    final editing = _draft != null;
    return Scaffold(
      appBar: AppBar(
        title: Text(editing ? l.homeCustomizeTitle : l.homeTitle),
        actions: editing
            ? [
                TextButton(
                  key: const Key('home-cancel'),
                  onPressed: () => setState(() => _draft = null),
                  child: Text(l.actionCancel),
                ),
                TextButton(
                  key: const Key('home-save'),
                  onPressed: _saveDraft,
                  child: Text(l.actionSave),
                ),
              ]
            : [
                // Só dentro do app (que fornece o idioma); a tela solta dos testes não tem.
                if (LanguageSettings.maybeOf(context) != null)
                  IconButton(
                    key: const Key('home-settings'),
                    tooltip: l.homeSettingsTooltip,
                    icon: const Icon(Icons.settings_outlined),
                    onPressed: () => Navigator.of(context).push(
                      MaterialPageRoute<void>(
                        builder: (_) => const SettingsScreen(),
                      ),
                    ),
                  ),
                IconButton(
                  key: const Key('home-customize'),
                  tooltip: l.homeCustomizeTooltip,
                  icon: const Icon(Icons.tune),
                  onPressed: () => setState(() => _draft = [..._layout]),
                ),
              ],
      ),
      body: editing ? _editor() : _dashboard(),
    );
  }

  Widget _editor() {
    final l = AppLocalizations.of(context);
    final draft = _draft!;
    return Column(
      children: [
        Align(
          alignment: Alignment.centerRight,
          child: TextButton.icon(
            key: const Key('home-reset'),
            onPressed: () => setState(() => _draft = defaultHomeLayout()),
            icon: const Icon(Icons.restore),
            label: Text(l.homeRestoreDefault),
          ),
        ),
        Expanded(
          child: ReorderableListView(
            buildDefaultDragHandles: false,
            onReorderItem: (oldIndex, newIndex) => setState(
              () => _draft = reorderHomeLayout(draft, oldIndex, newIndex),
            ),
            children: [
              for (var i = 0; i < draft.length; i++)
                ListTile(
                  key: Key('home-item-${draft[i].key.id}'),
                  leading: ReorderableDragStartListener(
                    key: Key('home-handle-${draft[i].key.id}'),
                    index: i,
                    child: const Icon(Icons.drag_handle),
                  ),
                  title: Text(homeWidgetName(l, draft[i].key)),
                  trailing: Row(
                    mainAxisSize: MainAxisSize.min,
                    children: [
                      TextButton(
                        key: Key('home-wide-${draft[i].key.id}'),
                        onPressed: () => _updateDraft(
                          i,
                          (c) => c.copyWith(wide: !c.wide),
                        ),
                        child: Text(
                          draft[i].wide ? l.homeWidthFull : l.homeWidthHalf,
                        ),
                      ),
                      Switch(
                        key: Key('home-visible-${draft[i].key.id}'),
                        value: draft[i].visible,
                        onChanged: (visible) =>
                            _updateDraft(i, (c) => c.copyWith(visible: visible)),
                      ),
                    ],
                  ),
                ),
            ],
          ),
        ),
      ],
    );
  }

  Widget _dashboard() {
    final l = AppLocalizations.of(context);
    final rows = homeRows(_layout);
    return RefreshIndicator(
      onRefresh: _refresh,
      child: ListView(
        padding: const EdgeInsets.all(16),
        children: [
          if (_error != null)
            Card(
              key: const Key('home-error'),
              color: Theme.of(context).colorScheme.errorContainer,
              child: Padding(
                padding: const EdgeInsets.all(12),
                child: Text(l.homeLoadFailed('$_error')),
              ),
            ),
          if (rows.isEmpty)
            Padding(
              padding: const EdgeInsets.all(32),
              child: Text(l.homeAllHidden, textAlign: TextAlign.center),
            ),
          for (final row in rows)
            Padding(
              padding: const EdgeInsets.only(bottom: 12),
              child: IntrinsicHeight(
                child: Row(
                  crossAxisAlignment: CrossAxisAlignment.stretch,
                  children: [
                    for (var i = 0; i < row.length; i++) ...[
                      if (i > 0) const SizedBox(width: 12),
                      Expanded(child: _card(row[i])),
                    ],
                    // meia largura sem par continua com a largura de meia
                    if (row.length == 1 && !row.first.wide) ...[
                      const SizedBox(width: 12),
                      const Expanded(child: SizedBox.shrink()),
                    ],
                  ],
                ),
              ),
            ),
        ],
      ),
    );
  }

  Widget _card(HomeWidgetConfig config) {
    final l = AppLocalizations.of(context);
    final Widget content;
    switch (config.key) {
      case HomeWidgetKey.totalValue:
        content = _totalValue();
      case HomeWidgetKey.profit:
        content = _profit();
      case HomeWidgetKey.allocation:
        content = _allocation();
      case HomeWidgetKey.netWorth:
        content = _netWorthCard();
      case HomeWidgetKey.twr:
        content = _twrCard();
    }
    return Card(
      key: Key('home-card-${config.key.id}'),
      margin: EdgeInsets.zero,
      child: Padding(
        padding: const EdgeInsets.all(16),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Text(
              homeWidgetName(l, config.key),
              style: Theme.of(context).textTheme.labelLarge,
            ),
            const SizedBox(height: 8),
            content,
          ],
        ),
      ),
    );
  }

  /// Enquanto carrega pela primeira vez, um indicador; com erro e sem dado, um traço.
  Widget _placeholder() {
    if (_loading) {
      return const SizedBox(
        height: 20,
        width: 20,
        child: CircularProgressIndicator(strokeWidth: 2),
      );
    }
    return const Text('—');
  }

  Widget _totalValue() {
    final l = AppLocalizations.of(context);
    final summary = _summary;
    if (summary == null) return _placeholder();
    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        _bigNumber(
          Text(
            formatMoney(summary.totalValue, summary.base, locale: l.localeName),
            key: const Key('home-total-value-text'),
            style: Theme.of(context).textTheme.headlineSmall,
          ),
        ),
        if (summary.itemsMissing > 0)
          Text(
            l.homeTotalMissing(summary.itemsMissing),
            key: const Key('home-total-value-missing'),
            style: Theme.of(context).textTheme.bodySmall,
          ),
      ],
    );
  }

  Widget _profit() {
    final l = AppLocalizations.of(context);
    final summary = _summary;
    if (summary == null) return _placeholder();
    final profit = summary.profit;
    final percent = summary.profitPercent;
    final scheme = Theme.of(context).colorScheme;
    final color = homeProfitColor(profit, scheme);
    // O percentual é o número grande (cabe na meia largura); o valor em reais vai
    // embaixo. Sem custo para dividir (percentual nulo), o valor em reais é o grande.
    final amount = profit == null
        ? null
        : homeProfitAmountLabel(profit, summary.base, locale: l.localeName);
    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        _bigNumber(
          Text(
            percent != null
                ? homeProfitPercentLabel(percent, locale: l.localeName)
                : (amount ?? '—'),
            key: const Key('home-profit-text'),
            style: Theme.of(
              context,
            ).textTheme.headlineSmall?.copyWith(color: color),
          ),
        ),
        if (percent != null && amount != null)
          _bigNumber(
            Text(
              amount,
              key: const Key('home-profit-amount'),
              style: Theme.of(
                context,
              ).textTheme.bodyMedium?.copyWith(color: color),
            ),
          ),
        if (summary.profitExcluded > 0)
          Text(
            l.homeProfitExcluded(summary.profitExcluded),
            key: const Key('home-profit-excluded'),
            style: Theme.of(context).textTheme.bodySmall,
          ),
      ],
    );
  }

  /// 12M é o número grande; sem 12 meses medidos, o acumulado ocupa o lugar e o 12M some.
  /// Sem mês medido, ou com falha, um traço. A TWR do celular é bruta de imposto.
  Widget _twrCard() {
    final l = AppLocalizations.of(context);
    final months = _twr?.months ?? const <MonthlyReturn>[];
    if (_twrLoading) {
      return const SizedBox(
        height: 20,
        width: 20,
        child: CircularProgressIndicator(strokeWidth: 2),
      );
    }
    if (months.isEmpty) {
      return const Text('—', key: Key('home-twr-text'));
    }
    final cumulative = months.last.rCumulativePct;
    final trailing = trailingTwelveMonthPct([
      for (final m in months) m.rCumulativePct,
    ]);
    final big = trailing ?? cumulative;
    final scheme = Theme.of(context).colorScheme;
    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        _bigNumber(
          Text(
            homeProfitPercentLabel(big, locale: l.localeName),
            key: const Key('home-twr-text'),
            style: Theme.of(context).textTheme.headlineSmall?.copyWith(
              color: homeProfitColor(big, scheme),
            ),
          ),
        ),
        if (trailing != null)
          Text(
            l.profitabilityCumulative(
              homeProfitPercentLabel(cumulative, locale: l.localeName),
            ),
            key: const Key('home-twr-cumulative'),
            style: Theme.of(context).textTheme.bodyMedium,
          ),
        Text(
          l.profitabilityBeforeTax,
          style: Theme.of(context).textTheme.bodySmall,
        ),
      ],
    );
  }

  Widget _allocation() {
    final l = AppLocalizations.of(context);
    final summary = _summary;
    if (summary == null) return _placeholder();
    if (summary.allocation.isEmpty) return Text(l.homeNoPositions);
    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        ClipRRect(
          borderRadius: BorderRadius.circular(6),
          // Com o total não finito nenhuma proporção é conhecida (a legenda escreve "—"): bloco neutro,
          // sem fatias, em vez de uma divisão 50/50 que não existe.
          child: summary.totalValue.isFinite && summary.allocation.isEmpty
              ? Row(
                  children: [
                    for (final (i, slice) in summary.allocation.indexed)
                      Expanded(
                        // `NaN.round()` lança. Com o total finito o share é finito na prática; a guarda é defesa.
                        flex: slice.share.isFinite ? (slice.share * 1000).round().clamp(1, 1000) : 1,
                        child: Container(height: 14, color: _colorAt(i)),
                      ),
                  ],
                )
              : Container(
                  key: const Key('home-allocation-bar-neutral'),
                  height: 14,
                  color: Theme.of(context).colorScheme.outlineVariant,
                ),
        ),
        const SizedBox(height: 12),
        for (final (i, slice) in summary.allocation.indexed)
          Padding(
            key: Key('home-allocation-row-${slice.assetClass.value}'),
            padding: const EdgeInsets.symmetric(vertical: 2),
            child: Row(
              children: [
                Container(
                  width: 10,
                  height: 10,
                  decoration: BoxDecoration(
                    color: _colorAt(i),
                    shape: BoxShape.circle,
                  ),
                ),
                const SizedBox(width: 8),
                Expanded(child: Text(assetClassName(l, slice.assetClass))),
                // Com o total não finito (um ativo Infinity, ou classes que somam além de ~1,8e308, o
                // máximo do `double`) toda proporção é desconhecida: a fatia finita teria share 0 e
                // "0,0%" afirmaria o que não existe.
                Text(
                  summary.totalValue.isFinite && slice.share.isFinite
                      ? '${formatFixed(slice.share * 100, 1, locale: l.localeName)}%'
                      : '—',
                ),
              ],
            ),
          ),
      ],
    );
  }

  Widget _netWorthCard() {
    final l = AppLocalizations.of(context);
    final net = _netWorth;
    if (net == null) return _placeholder();
    Widget line(String label, double value, {String? key}) => Padding(
      padding: const EdgeInsets.symmetric(vertical: 2),
      child: Row(
        children: [
          Expanded(child: Text(label)),
          Text(
            formatMoney(value, net.base, locale: l.localeName),
            key: key == null ? null : Key(key),
          ),
        ],
      ),
    );
    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        _bigNumber(
          Text(
            formatMoney(net.total, net.base, locale: l.localeName),
            key: const Key('home-net-worth-text'),
            style: Theme.of(context).textTheme.headlineSmall,
          ),
        ),
        const SizedBox(height: 8),
        line(l.homeCash, net.cash),
        line(l.homePortfolio, net.portfolio),
        if (net.loansReceivable != 0) line(l.homeLoansReceivable, net.loansReceivable),
        if (net.debt != 0) line(l.homeDebts, -net.debt),
        if (net.itemsMissingFx > 0)
          Text(
            l.homeNetWorthMissing(net.itemsMissingFx),
            style: Theme.of(context).textTheme.bodySmall,
          ),
        if (_fxFailed.isNotEmpty)
          Text(
            l.homeFxUnavailable((_fxFailed.toList()..sort()).join(', ')),
            style: Theme.of(context).textTheme.bodySmall,
          ),
      ],
    );
  }
}
