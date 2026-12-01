import 'dart:async' show unawaited;

import 'package:flutter/foundation.dart' show visibleForTesting;
import 'package:path/path.dart';
import 'package:sqflite/sqflite.dart';

import '../domain/crypto_score.dart';

/// Banco local do portfolio — 13 classes de ativo (as 9 com cotação
/// automática via `QuoteDispatcher`, mais Tesouro Direto/Renda Fixa — sem
/// cotação, só campos `fi_*` na transação de compra — e Imóvel/Empresa não
/// listada — cadastro manual, histórico de avaliação em `asset_valuations`,
/// ver `AssetClassMeta`), 8 tipos de transação
/// (compra/venda/aporte/retirada/provento/transferencia/come_cotas/amortizacao —
/// ver `TransactionTypeMeta`) e custódia (conta/corretora, sem `workspace_id` —
/// diferente do desktop, o mobile não tem Workspace).
///
/// Ao contrário do desktop (que exige `sea-orm-cli migrate up` manual), as
/// tabelas nascem sozinhas no `onCreate`, na primeira abertura — não existe
/// usuário/DBA rodando migração à mão num app mobile. `onUpgrade` cobre só
/// quem já tinha o app instalado antes de uma coluna nova aparecer.
class AppDatabase {
  // Guarda o Future da abertura, não o Database: chamadas concorrentes antes de
  // a primeira terminar esperam o mesmo Future em vez de abrir de novo
  // (`_instance ??= await _open()` só atribuía depois do await).
  static Future<Database>? _opening;

  /// A conexão, depois que `_opening` completa com sucesso. Permite a
  /// `resetForTest` fechar sem esperar por uma abertura em andamento.
  static Database? _opened;

  /// Quem abre o arquivo. Só para teste: contar aberturas e simular falha.
  @visibleForTesting
  static Future<Database> Function() openerForTest = _open;

  static Future<Database> instance() {
    final existing = _opening;
    if (existing != null) return existing;
    final opening = _opening = openerForTest();
    // Uma abertura que falhou não pode ficar em cache: a próxima tenta de novo.
    // O `identical` evita apagar uma abertura mais nova (após `resetForTest`).
    // Quem chamou continua recebendo o erro pelo `opening` devolvido.
    unawaited(
      opening.then<void>(
        (db) {
          if (identical(_opening, opening)) _opened = db;
        },
        onError: (Object _) {
          if (identical(_opening, opening)) _opening = null;
        },
      ),
    );
    return opening;
  }

  /// Fecha e esquece a conexão: o próximo `instance()` reabre (e migra) o arquivo
  /// que `getDatabasesPath()` apontar nesse momento. Só para teste.
  @visibleForTesting
  static Future<void> resetForTest() async {
    final opening = _opening;
    final opened = _opened;
    _opening = null;
    _opened = null;
    if (opened != null) {
      await opened.close();
    } else if (opening != null) {
      // Abertura ainda em andamento: não se espera por ela (um tearDown sob o
      // relógio falso do flutter_test ficaria parado). Fecha quando terminar.
      unawaited(opening.then<void>((db) => db.close(), onError: (Object _) {}));
    }
  }

  static Future<Database> _open() async {
    final path = join(await getDatabasesPath(), 'anchor_mobile.db');
    return openDatabase(
      path,
      version: 28,
      onCreate: (db, version) async {
        await db.execute('''
          CREATE TABLE assets (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            ticker TEXT NOT NULL,
            name TEXT NOT NULL,
            asset_class TEXT NOT NULL,
            currency TEXT NOT NULL,
            created_at TEXT NOT NULL,
            external_id TEXT,
            equity_shares_owned REAL,
            equity_total_shares REAL,
            equity_company_valuation REAL,
            cnpj TEXT,
            dirpf_group TEXT,
            dirpf_code TEXT,
            dirpf_country TEXT
          )
        ''');
        await db.execute('''
          CREATE TABLE custodias (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            instituicao TEXT NOT NULL,
            titular TEXT NOT NULL,
            created_at TEXT NOT NULL
          )
        ''');
        await db.execute('''
          CREATE TABLE portfolio_transactions (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            asset_id INTEGER REFERENCES assets(id) ON DELETE CASCADE,
            custodia_id INTEGER REFERENCES custodias(id),
            transfer_to_custodia_id INTEGER REFERENCES custodias(id),
            transaction_type TEXT NOT NULL,
            quantity REAL,
            unit_price REAL,
            total_value REAL NOT NULL,
            transaction_date TEXT NOT NULL,
            notes TEXT,
            created_at TEXT NOT NULL,
            fi_emissor TEXT,
            fi_indexador TEXT,
            fi_taxa_percentual REAL,
            fi_data_vencimento TEXT,
            fi_liquidez TEXT,
            fee REAL,
            foreign_tax_withheld REAL,
            loss_credit_used REAL,
            foreign_tax_paid_on TEXT,
            fx_rate_override REAL
          )
        ''');
        await db.execute('''
          CREATE TABLE asset_valuations (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            asset_id INTEGER NOT NULL REFERENCES assets(id) ON DELETE CASCADE,
            valuation_date TEXT NOT NULL,
            value REAL NOT NULL,
            origin TEXT NOT NULL,
            notes TEXT,
            created_at TEXT NOT NULL
          )
        ''');
        await db.execute('''
          CREATE TABLE asset_attachments (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            asset_id INTEGER NOT NULL REFERENCES assets(id) ON DELETE CASCADE,
            original_file_name TEXT NOT NULL,
            stored_relative_path TEXT NOT NULL,
            file_size_bytes INTEGER NOT NULL,
            content_type TEXT,
            document_type TEXT,
            created_at TEXT NOT NULL
          )
        ''');
        await _createFundTables(db);
        await _createFinanceTables(db);
        await _createCryptoScoreTables(db);
        await _createStockValuationTables(db);
        await _createWatchlistTables(db);
        await _createPriceHistoryTables(db);
        await _createThesisTables(db);
        await _createThesisAttachmentTables(db);
      },
      onUpgrade: (db, oldVersion, newVersion) async {
        if (oldVersion < 2) {
          await db.execute('ALTER TABLE assets ADD COLUMN external_id TEXT');
        }
        if (oldVersion < 3) {
          // `aporte`/`retirada` não referenciam ativo e `provento` não tem
          // quantidade/preço unitário — SQLite não altera constraint NOT
          // NULL via ALTER TABLE, então a tabela é recriada com o schema
          // relaxado e os dados existentes copiados.
          await db.execute('''
            CREATE TABLE portfolio_transactions_new (
              id INTEGER PRIMARY KEY AUTOINCREMENT,
              asset_id INTEGER REFERENCES assets(id) ON DELETE CASCADE,
              transaction_type TEXT NOT NULL,
              quantity REAL,
              unit_price REAL,
              total_value REAL NOT NULL,
              transaction_date TEXT NOT NULL,
              notes TEXT,
              created_at TEXT NOT NULL
            )
          ''');
          await db.execute('''
            INSERT INTO portfolio_transactions_new
            SELECT id, asset_id, transaction_type, quantity, unit_price,
                   total_value, transaction_date, notes, created_at
            FROM portfolio_transactions
          ''');
          await db.execute('DROP TABLE portfolio_transactions');
          await db.execute(
            'ALTER TABLE portfolio_transactions_new RENAME TO portfolio_transactions',
          );
        }
        if (oldVersion < 4) {
          await db.execute('''
            CREATE TABLE custodias (
              id INTEGER PRIMARY KEY AUTOINCREMENT,
              instituicao TEXT NOT NULL,
              titular TEXT NOT NULL,
              created_at TEXT NOT NULL
            )
          ''');
          await db.execute(
            'ALTER TABLE portfolio_transactions ADD COLUMN custodia_id INTEGER REFERENCES custodias(id)',
          );
          await db.execute(
            'ALTER TABLE portfolio_transactions ADD COLUMN transfer_to_custodia_id INTEGER REFERENCES custodias(id)',
          );
        }
        if (oldVersion < 5) {
          await db.execute(
            'ALTER TABLE assets ADD COLUMN equity_shares_owned REAL',
          );
          await db.execute(
            'ALTER TABLE assets ADD COLUMN equity_total_shares REAL',
          );
          await db.execute(
            'ALTER TABLE assets ADD COLUMN equity_company_valuation REAL',
          );
          await db.execute(
            'ALTER TABLE portfolio_transactions ADD COLUMN fi_emissor TEXT',
          );
          await db.execute(
            'ALTER TABLE portfolio_transactions ADD COLUMN fi_indexador TEXT',
          );
          await db.execute(
            'ALTER TABLE portfolio_transactions ADD COLUMN fi_taxa_percentual REAL',
          );
          await db.execute(
            'ALTER TABLE portfolio_transactions ADD COLUMN fi_data_vencimento TEXT',
          );
          await db.execute(
            'ALTER TABLE portfolio_transactions ADD COLUMN fi_liquidez TEXT',
          );
          await db.execute('''
            CREATE TABLE asset_valuations (
              id INTEGER PRIMARY KEY AUTOINCREMENT,
              asset_id INTEGER NOT NULL REFERENCES assets(id) ON DELETE CASCADE,
              valuation_date TEXT NOT NULL,
              value REAL NOT NULL,
              origin TEXT NOT NULL,
              notes TEXT,
              created_at TEXT NOT NULL
            )
          ''');
        }
        if (oldVersion < 6) {
          await db.execute('''
            CREATE TABLE asset_attachments (
              id INTEGER PRIMARY KEY AUTOINCREMENT,
              asset_id INTEGER NOT NULL REFERENCES assets(id) ON DELETE CASCADE,
              original_file_name TEXT NOT NULL,
              stored_relative_path TEXT NOT NULL,
              file_size_bytes INTEGER NOT NULL,
              content_type TEXT,
              document_type TEXT,
              created_at TEXT NOT NULL
            )
          ''');
        }
        if (oldVersion < 7) {
          // Taxa da compra/venda; linhas antigas ficam sem taxa (nula).
          await db.execute(
            'ALTER TABLE portfolio_transactions ADD COLUMN fee REAL',
          );
        }
        if (oldVersion < 8) {
          // Imposto retido no exterior sobre o provento; linhas antigas ficam
          // sem retenção (nula).
          await db.execute(
            'ALTER TABLE portfolio_transactions ADD COLUMN foreign_tax_withheld REAL',
          );
        }
        if (oldVersion < 9) {
          // Fundos: tipo do fundo e valor da cota por data.
          await _createFundTables(db);
        }
        if (oldVersion < 10) {
          // Leitura da cota pela CVM: CNPJ do fundo (no ativo, como no desktop) e a
          // subclasse escolhida. Quem veio do v9 já tem `fund_details` sem a coluna;
          // quem veio de antes acabou de criá-la no passo acima, já com a coluna.
          await db.execute('ALTER TABLE assets ADD COLUMN cnpj TEXT');
          if (oldVersion >= 9) {
            await db.execute(
              'ALTER TABLE fund_details ADD COLUMN cvm_subclass TEXT',
            );
          }
        }
        if (oldVersion < 11) {
          // Compensação de prejuízo entre fundos: a administradora (ou intermediário)
          // agrupa os fundos que se compensam. Quem veio de antes do v9 acabou de criar
          // `fund_details` já com a coluna.
          if (oldVersion >= 9) {
            await db.execute(
              'ALTER TABLE fund_details ADD COLUMN administrator TEXT',
            );
          }
        }
        if (oldVersion < 12) {
          // Fundos fechados e exclusivos (Lei 14.754): a estrutura do fundo e a opção
          // do estoque de 2023. Mesma regra do v10 e do v11: quem veio de antes do v9
          // acabou de criar `fund_details` já com as colunas.
          if (oldVersion >= 9) {
            await db.execute(
              "ALTER TABLE fund_details ADD COLUMN structure TEXT NOT NULL DEFAULT 'aberto'",
            );
            await db.execute(
              'ALTER TABLE fund_details ADD COLUMN estoque_option TEXT',
            );
          }
        }
        if (oldVersion < 13) {
          // Crédito de prejuízo que a administradora usou num come-cotas registrado
          // (rendimento abatido, em BRL); linhas antigas ficam sem valor (nulo =
          // não informado). `portfolio_transactions` existe em toda versão antiga.
          await db.execute(
            'ALTER TABLE portfolio_transactions ADD COLUMN loss_credit_used REAL',
          );
        }
        if (oldVersion < 14) {
          // Grupo, código e país da ficha "Bens e Direitos", informados pelo usuário em
          // cada ativo; linhas antigas ficam sem valor (nulo = não informado).
          for (final column in ['dirpf_group', 'dirpf_code', 'dirpf_country']) {
            await db.execute('ALTER TABLE assets ADD COLUMN $column TEXT');
          }
        }
        if (oldVersion < 15) {
          // Dia em que o imposto retido no exterior foi pago (o crédito converte pela
          // PTAX de compra dele); linhas antigas ficam sem valor (nulo = o dia do
          // provento).
          await db.execute(
            'ALTER TABLE portfolio_transactions ADD COLUMN foreign_tax_paid_on TEXT',
          );
        }
        if (oldVersion < 16) {
          // Já nasce com categorias (v17), transferências (v18), dívidas (v19)
          // e empréstimos (v20).
          await _createFinanceTables(db);
        }
        if (oldVersion == 16) {
          await db.execute(
            'ALTER TABLE general_transactions ADD COLUMN category_id INTEGER',
          );
          await _createCategoriesTable(db);
        }
        if (oldVersion == 16 || oldVersion == 17) {
          await db.execute(
            'ALTER TABLE general_transactions ADD COLUMN transfer_id INTEGER',
          );
        }
        if (oldVersion >= 16 && oldVersion < 19) {
          await _createLiabilityTables(db);
        }
        if (oldVersion >= 16 && oldVersion < 20) {
          await _createLoanTables(db);
        }
        if (oldVersion < 21) {
          await _createCryptoScoreTables(db);
        }
        if (oldVersion < 22) {
          await _createStockValuationTables(db);
        }
        if (oldVersion < 23) {
          await _createWatchlistTables(db);
        }
        if (oldVersion < 24) {
          await _createPriceHistoryTables(db);
        }
        if (oldVersion < 25) {
          await _createThesisTables(db);
        }
        if (oldVersion < 26) {
          await _createThesisAttachmentTables(db);
        }
        if (oldVersion < 27) {
          // Câmbio digitado pelo usuário no IR de exterior (BRL por unidade da moeda); nulo =
          // o câmbio automático (PTAX, com o de mercado de reserva).
          await db.execute(
            'ALTER TABLE portfolio_transactions ADD COLUMN fx_rate_override REAL',
          );
        }
        if (oldVersion >= 16 && oldVersion < 28) {
          // Taxa de referência do câmbio gravada na perna de saída da transferência (moeda de destino
          // por 1 da de origem); nulo = não registrada. Antes da v16 a tabela nasce pelo
          // `_createFinanceTables`, que já traz a coluna: o `ALTER` repetido daria erro.
          await db.execute(
            'ALTER TABLE general_transactions ADD COLUMN fx_reference_rate REAL',
          );
        }
      },
    );
  }

  /// Metadados dos anexos das teses; o arquivo vive em disco, na pasta de documentos do app.
  /// Sem FK (o `PRAGMA foreign_keys` está desligado): quem apaga a tese apaga os arquivos e as
  /// linhas daqui (`ThesisRepository.delete`).
  static Future<void> _createThesisAttachmentTables(Database db) async {
    await db.execute('''
      CREATE TABLE thesis_attachments (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        thesis_id INTEGER NOT NULL,
        original_file_name TEXT NOT NULL,
        stored_relative_path TEXT NOT NULL,
        file_size_bytes INTEGER NOT NULL,
        content_type TEXT,
        created_at TEXT NOT NULL
      )
    ''');
  }

  /// Teses de investimento: título, texto em Markdown e vínculo opcional com um ativo
  /// (`asset_id` nulo = global/macro). Sem `workspace_id` (o mobile não tem Workspace) e sem
  /// FK: o `PRAGMA foreign_keys` não está ligado, então a tese de um ativo apagado segue na
  /// lista como global (o repositório não depende do `REFERENCES`).
  static Future<void> _createThesisTables(Database db) async {
    await db.execute('''
      CREATE TABLE theses (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        asset_id INTEGER,
        title TEXT NOT NULL,
        content_markdown TEXT NOT NULL,
        created_at TEXT NOT NULL,
        updated_at TEXT NOT NULL
      )
    ''');
  }

  /// Fechamento mensal por ticker e desdobramentos, para a rentabilidade (TWR). É cache do
  /// Yahoo: "atualizar histórico" apaga e regrava as linhas do ticker. Só cria tabelas novas;
  /// guardado por ticker (como a `stock_price_history` do desktop), sem ligação com `assets`.
  static Future<void> _createPriceHistoryTables(Database db) async {
    await db.execute('''
      CREATE TABLE price_month_close (
        ticker TEXT NOT NULL,
        month TEXT NOT NULL,
        close REAL NOT NULL,
        PRIMARY KEY (ticker, month)
      )
    ''');
    await db.execute('''
      CREATE TABLE price_split_event (
        ticker TEXT NOT NULL,
        split_date TEXT NOT NULL,
        PRIMARY KEY (ticker, split_date)
      )
    ''');
  }

  /// Watchlists nomeadas, seus itens e os favoritos (estrela). Sem `workspace_id`: o mobile
  /// não tem Workspace. Só cria tabelas novas. O `PRAGMA foreign_keys` não está ligado neste
  /// banco, então o `REFERENCES` não faz cascata: quem apaga uma lista apaga os itens dela
  /// (`WatchlistRepository.deleteWatchlist`) e as listagens fazem `JOIN` com `assets`, o que
  /// esconde item ou favorito de ativo apagado.
  static Future<void> _createWatchlistTables(Database db) async {
    await db.execute('''
      CREATE TABLE watchlists (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        name TEXT NOT NULL,
        created_at TEXT NOT NULL
      )
    ''');
    await db.execute('''
      CREATE TABLE watchlist_items (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        watchlist_id INTEGER NOT NULL REFERENCES watchlists(id) ON DELETE CASCADE,
        asset_id INTEGER NOT NULL REFERENCES assets(id) ON DELETE CASCADE,
        target_price REAL,
        notes TEXT,
        created_at TEXT NOT NULL,
        UNIQUE (watchlist_id, asset_id)
      )
    ''');
    await db.execute('''
      CREATE TABLE asset_favorites (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        asset_id INTEGER NOT NULL UNIQUE REFERENCES assets(id) ON DELETE CASCADE,
        created_at TEXT NOT NULL
      )
    ''');
  }

  /// Valuation de ações: um cálculo salvo por linha, append-only (cada save é
  /// uma linha nova, como no desktop). As premissas ficam em `inputs_json`
  /// (as chaves de `domain/valuation_fields.dart`) em vez de uma tabela por
  /// modelo; `model` é o identificador do desktop (`ValuationModel.value`).
  /// Só cria uma tabela nova: nenhuma tabela existente é tocada.
  static Future<void> _createStockValuationTables(Database db) async {
    await db.execute('''
      CREATE TABLE IF NOT EXISTS stock_valuations (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        ticker TEXT NOT NULL,
        model TEXT NOT NULL,
        reference_year INTEGER NOT NULL,
        current_price REAL NOT NULL,
        fair_price REAL NOT NULL,
        safety_margin REAL NOT NULL,
        verdict TEXT NOT NULL,
        inputs_json TEXT NOT NULL,
        created_at TEXT NOT NULL
      )
    ''');
  }

  /// Score cripto: os limites editáveis de cada indicador, semeados com os de
  /// fábrica de `domain/crypto_score.dart`, e as leituras gravadas. As leituras
  /// são append-only (sem índice único: o score pega a mais recente) e guardam o
  /// `signal` já classificado, que o repositório recalcula ao editar um limite.
  /// A semeadura roda uma vez (no `onCreate` ou no upgrade para a v21); o
  /// `ignore` só impede que a `UNIQUE (coin, indicator)` derrube a migração.
  static Future<void> _createCryptoScoreTables(Database db) async {
    await db.execute('''
      CREATE TABLE indicator_thresholds (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        coin TEXT NOT NULL,
        indicator TEXT NOT NULL,
        green_boundary REAL NOT NULL,
        red_boundary REAL NOT NULL,
        updated_at TEXT NOT NULL,
        UNIQUE (coin, indicator)
      )
    ''');
    await db.execute('''
      CREATE TABLE crypto_indicators (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        coin TEXT NOT NULL,
        indicator TEXT NOT NULL,
        reading_date TEXT NOT NULL,
        raw_value REAL NOT NULL,
        signal TEXT NOT NULL,
        source TEXT NOT NULL,
        created_at TEXT NOT NULL
      )
    ''');
    final now = DateTime.now().toIso8601String();
    final batch = db.batch();
    for (final coin in [coinEth, coinBtc, coinAda, coinXrp, coinBnb]) {
      for (final (indicator, green, red) in defaultThresholds(coin)) {
        batch.insert('indicator_thresholds', {
          'coin': coin,
          'indicator': indicator,
          'green_boundary': green,
          'red_boundary': red,
          'updated_at': now,
        }, conflictAlgorithm: ConflictAlgorithm.ignore);
      }
    }
    await batch.commit(noResult: true);
  }

  /// Finanças Gerais: contas em qualquer moeda, lançamentos de receita e
  /// despesa e as preferências do app (a moeda base). `valor` é sempre a
  /// grandeza positiva; o sinal vem do tipo (como no desktop). O
  /// `PRAGMA foreign_keys` não está ligado neste banco, então quem apaga uma
  /// conta apaga os lançamentos dela (`GeneralFinanceRepository.deleteAccount`).
  static Future<void> _createFinanceTables(Database db) async {
    await db.execute('''
      CREATE TABLE bank_accounts (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        nome TEXT NOT NULL,
        titular TEXT NOT NULL,
        currency TEXT NOT NULL,
        created_at TEXT NOT NULL
      )
    ''');
    await db.execute('''
      CREATE TABLE general_transactions (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        bank_account_id INTEGER NOT NULL REFERENCES bank_accounts(id) ON DELETE CASCADE,
        transaction_type TEXT NOT NULL,
        valor REAL NOT NULL,
        transaction_date TEXT NOT NULL,
        notes TEXT,
        created_at TEXT NOT NULL,
        category_id INTEGER REFERENCES general_transaction_categories(id),
        transfer_id INTEGER,
        fx_reference_rate REAL
      )
    ''');
    await db.execute('''
      CREATE TABLE app_settings (
        key TEXT PRIMARY KEY,
        value TEXT NOT NULL
      )
    ''');
    await _createCategoriesTable(db);
    await _createLiabilityTables(db);
    await _createLoanTables(db);
  }

  /// Empréstimos concedidos a terceiros, os devedores e as baixas manuais. Com
  /// conta, o principal e cada recebimento são lançamentos da conta
  /// (`general_transaction_id`), apagados junto pelo repositório (sem cascata
  /// do banco).
  static Future<void> _createLoanTables(Database db) async {
    await db.execute('''
      CREATE TABLE borrowers (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        nome TEXT NOT NULL,
        notes TEXT,
        created_at TEXT NOT NULL
      )
    ''');
    await db.execute('''
      CREATE TABLE loans (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        borrower_id INTEGER NOT NULL REFERENCES borrowers(id),
        bank_account_id INTEGER REFERENCES bank_accounts(id),
        general_transaction_id INTEGER REFERENCES general_transactions(id),
        principal REAL NOT NULL,
        taxa_mensal_percentual REAL,
        data_inicio TEXT NOT NULL,
        include_in_net_worth INTEGER NOT NULL,
        currency TEXT NOT NULL,
        notes TEXT,
        created_at TEXT NOT NULL
      )
    ''');
    await db.execute('''
      CREATE TABLE loan_repayments (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        loan_id INTEGER NOT NULL REFERENCES loans(id),
        bank_account_id INTEGER REFERENCES bank_accounts(id),
        general_transaction_id INTEGER REFERENCES general_transactions(id),
        data TEXT NOT NULL,
        valor_recebido REAL NOT NULL,
        valor_baixado REAL NOT NULL,
        notes TEXT,
        created_at TEXT NOT NULL
      )
    ''');
  }

  /// Dívida com parcelas geradas e o detalhe de juros/amortização de cada uma;
  /// o caixa é o `general_transactions` apontado por `general_transaction_id`.
  /// Quem apaga a dívida apaga também esses lançamentos
  /// (`GeneralFinanceRepository.deleteLiability`), sem cascata do banco.
  static Future<void> _createLiabilityTables(Database db) async {
    await db.execute('''
      CREATE TABLE liabilities (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        bank_account_id INTEGER NOT NULL REFERENCES bank_accounts(id),
        nome TEXT NOT NULL,
        titular TEXT NOT NULL,
        principal REAL NOT NULL,
        taxa_percentual REAL NOT NULL,
        prazo_meses INTEGER NOT NULL,
        sistema_amortizacao TEXT NOT NULL,
        data_inicio TEXT NOT NULL,
        created_at TEXT NOT NULL
      )
    ''');
    await db.execute('''
      CREATE TABLE liability_installments (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        liability_id INTEGER NOT NULL REFERENCES liabilities(id),
        general_transaction_id INTEGER NOT NULL REFERENCES general_transactions(id),
        numero_parcela INTEGER NOT NULL,
        valor_parcela REAL NOT NULL,
        valor_juros REAL NOT NULL,
        valor_amortizacao REAL NOT NULL,
        saldo_devedor_apos REAL NOT NULL,
        data_vencimento TEXT NOT NULL
      )
    ''');
  }

  /// Categoria de lançamento com limite mensal opcional (na moeda base).
  /// Sem `ON DELETE SET NULL` efetivo (sem `foreign_keys`): quem apaga uma
  /// categoria limpa o `category_id` dos lançamentos
  /// (`GeneralFinanceRepository.deleteCategory`).
  static Future<void> _createCategoriesTable(Database db) async {
    await db.execute('''
      CREATE TABLE general_transaction_categories (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        nome TEXT NOT NULL,
        limite_mensal REAL,
        created_at TEXT NOT NULL
      )
    ''');
  }

  /// Tipo tributário do fundo e valores de cota lançados (mesmas tabelas do
  /// desktop; `source` já prevê a leitura da CVM, que o mobile ainda não faz).
  static Future<void> _createFundTables(Database db) async {
    await db.execute('''
      CREATE TABLE fund_details (
        asset_id INTEGER PRIMARY KEY REFERENCES assets(id) ON DELETE CASCADE,
        term TEXT NOT NULL,
        cvm_subclass TEXT,
        administrator TEXT,
        structure TEXT NOT NULL DEFAULT 'aberto',
        estoque_option TEXT
      )
    ''');
    await db.execute('''
      CREATE TABLE fund_quota_values (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        asset_id INTEGER NOT NULL REFERENCES assets(id) ON DELETE CASCADE,
        quota_date TEXT NOT NULL,
        value REAL NOT NULL,
        source TEXT NOT NULL DEFAULT 'manual',
        notes TEXT,
        created_at TEXT NOT NULL
      )
    ''');
  }
}
