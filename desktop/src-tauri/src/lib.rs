use std::sync::atomic::AtomicBool;

use tauri::Manager;

mod alert_checker;
mod arweave;
mod backup;
mod backup_arca;
mod carteira;
mod collection;
mod commands;
mod financas;
mod importacao;
mod ingestion;
mod workspace_file;
mod crypto_sources;
mod db;
mod dead_drop;
mod domain;
mod ecies;
// `entity/` é gerado pelo `sea-orm-cli`, inclusive o `prelude.rs` com atalhos
// (`Assets`, `Portfolio`...) que o código não usa. Silenciado aqui e não lá
// porque uma nova geração sobrescreveria qualquer ajuste dentro de `entity/`.
#[allow(unused_imports)]
mod entity;
mod error;
mod finance_api;
mod finance_core;
mod ipns_key;
mod lan_sweep;
mod modules;
mod pin_content_cipher;
mod storage;
mod sync_registry;
mod sync_snapshot_cipher;
mod wallet_viewer;
mod workspace_currency;
#[cfg(test)]
mod test_support;
#[cfg(test)]
mod flow_tests;
#[cfg(test)]
mod boundary_tests;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        // Fase 11.3 — conexão de banco precisa de um `AppHandle` pra resolver
        // `app_data_dir()` em build de release (`db::resolve_database_path`),
        // que só existe a partir daqui — não dá mais pra conectar antes do
        // `Builder` como antes.
        .setup(|app| {
            let handle = app.handle().clone();
            // P44 (j), B3: a troca do banco vivo pedida por um restore roda antes de a conexão
            // abrir/migrar o banco (ainda não há pool aberto nesta abertura). Fica em `lib.rs`
            // porque `db.rs` não é porta permitida para importar a folha `backup_arca`.
            if let Ok(data_dir) = app.path().app_data_dir() {
                let db_path = db::resolve_database_path(&handle);
                backup_arca::apply_pending_swap(&data_dir, &db_path)
                    .expect("failed to apply the pending restore");
            }
            let db = tauri::async_runtime::block_on(db::connect(&handle))
                .expect("failed to open or migrate the database");
            alert_checker::spawn_periodic_check(db.clone());
            ingestion::spawn_daily_ingestion(handle.clone(), db.clone());
            app.manage(db);

            // Fase 26 — zips grandes das fontes públicas (CVM, SEC) ficam no
            // diretório de cache do SO; sem ele o cache cai em `temp_dir()`.
            if let Ok(cache_dir) = app.path().app_cache_dir() {
                finance_core::disk_cache::init(cache_dir);
            }

            Ok(())
        })
        .manage(AtomicBool::new(false))
        .manage(commands::update_install::PendingUpdate::default())
        .manage(std::sync::Arc::new(backup_arca::key_flow::KeyFlow::default()))
        .manage(backup_arca::account::RemoteAccount::default())
        .invoke_handler(tauri::generate_handler![
            commands::update_check::check_for_update,
            commands::update_install::download_update,
            commands::update_install::install_update,
            commands::bazin::calculate_bazin,
            commands::bazin::save_bazin,
            commands::graham::calculate_graham,
            commands::graham::save_graham,
            commands::gordon::calculate_gordon,
            commands::gordon::save_gordon,
            commands::dcf::calculate_dcf,
            commands::dcf::save_dcf,
            commands::banks::calculate_banks,
            commands::banks::save_banks,
            commands::rim::calculate_rim,
            commands::rim::save_rim,
            commands::rnav::calculate_rnav,
            commands::rnav::save_rnav,
            commands::projected_ceiling::calculate_projected_ceiling,
            commands::projected_ceiling::save_projected_ceiling,
            commands::crypto_indicator::record_crypto_indicator,
            commands::crypto_indicator::list_crypto_indicators,
            commands::crypto_indicator::get_crypto_score,
            commands::crypto_indicator::list_crypto_score_history,
            commands::crypto_indicator::list_indicator_thresholds,
            commands::crypto_indicator::update_indicator_threshold,
            commands::crypto_indicator::reset_indicator_threshold,
            commands::valuation::list_valuations,
            commands::valuation::get_valuation_inputs,
            commands::valuation::update_valuation,
            commands::valuation::delete_valuation,
            commands::modules::get_modules,
            commands::modules::needs_module_onboarding,
            commands::modules::onboard_modules,
            commands::modules::set_module_enabled,
            commands::alert_rule::create_alert_rule,
            commands::alert_rule::list_alert_rules,
            commands::alert_rule::set_alert_rule_active,
            commands::alert_rule::delete_alert_rule,
            commands::collector::run_stock_collector,
            commands::collector::run_fx_collector,
            commands::collector::run_crypto_collector,
            commands::collector::list_stock_quotes,
            commands::screener::screen_stocks,
            commands::collector::list_stock_fundamentals,
            commands::collector::list_stock_dividends_avg,
            commands::collector::list_stock_dcf_fundamentals,
            commands::collector::list_stock_technicals,
            commands::collector::list_stock_dividend_payments,
            commands::collector::run_price_history_backfill,
            commands::collector::run_adjusted_close_backfill,
            commands::collector::run_benchmark_backfill,
            importacao::portfolio_io::export_transactions_csv,
            importacao::portfolio_io::preview_import,
            importacao::portfolio_io::commit_import,
            importacao::portfolio_io::stage_import,
            importacao::portfolio_io::list_import_pending,
            importacao::portfolio_io::confirm_import_pending,
            importacao::portfolio_io::discard_import_pending,
            importacao::portfolio_io::class_tax_hint,
            importacao::broker_settlement_io::stage_b3_settlements,
            importacao::fixed_income_io::stage_fixed_income_yield,
            importacao::fixed_income_io::confirm_yield_pending,
            importacao::statement_io::stage_statement,
            importacao::statement_io::list_statement_pending,
            importacao::statement_io::confirm_statement_pending,
            importacao::statement_io::discard_statement_pending,
            importacao::pending::count_pending,
            ingestion::get_fx_staleness,
            ingestion::list_ingestion_runs,
            ingestion::run_ingestion_now,
            commands::collector::list_stock_price_history,
            commands::collector::get_latest_crypto_fear_greed,
            commands::stock_notes::list_stock_notes,
            commands::stock_notes::save_stock_note,
            commands::truthid::test_truthid_connection,
            commands::truthid::send_test_sign_request,
            commands::truthid::create_cross_device_sign_request,
            commands::truthid::await_cross_device_sign_request_response,
            commands::truthid::update_sync_record,
            commands::truthid::pin_database_snapshot,
            commands::truthid::create_cross_device_pin_request,
            commands::truthid::push_pin_content,
            commands::truthid::await_cross_device_pin_response,
            commands::truthid::create_cross_device_sign_message_request,
            commands::truthid::await_cross_device_sign_message_response,
            commands::sync_registry::get_sync_record,
            commands::sync_registry::pull_and_verify_sync_snapshot,
            commands::workspace::get_workspace,
            commands::workspace::list_workspaces,
            commands::workspace::create_workspace,
            carteira::commands::portfolio::list_portfolios,
            carteira::commands::portfolio::create_portfolio,
            carteira::commands::portfolio::rename_portfolio,
            carteira::commands::custodia::list_custodias,
            carteira::commands::custodia::create_custodia,
            carteira::commands::custodia::delete_custodia,
            carteira::commands::asset::list_assets,
            carteira::commands::asset::create_asset,
            carteira::commands::asset::update_asset_cnpj,
            carteira::commands::asset::update_asset_equity,
            carteira::commands::asset::update_asset_underlying_class,
            carteira::commands::asset::update_asset_dirpf,
            carteira::commands::asset::set_asset_update_2023,
            commands::fii::resolve_fii_cnpj,
            commands::fii::run_fii_cvm_collector,
            commands::fii::list_fii_cvm_monthly,
            commands::fii::list_fii_cvm_properties,
            commands::fii::list_fii_financial_statements,
            carteira::commands::pension::estimate_pension_redemption,
            carteira::commands::pension::estimate_pension_deduction_limit,
            carteira::commands::pension::pension_declaration,
            commands::data_source_credentials::list_data_source_credentials,
            commands::data_source_credentials::set_data_source_credential,
            commands::data_source_credentials::clear_data_source_credential,
            commands::storage_settings::get_storage_settings,
            commands::storage_settings::set_storage_settings,
            commands::wallet_viewer::wallet_viewer_get_settings,
            commands::wallet_viewer::wallet_viewer_set_enabled,
            commands::wallet_viewer::wallet_viewer_list_addresses,
            commands::wallet_viewer::wallet_viewer_add_address,
            commands::wallet_viewer::wallet_viewer_remove_address,
            commands::wallet_viewer::wallet_viewer_get_balances,
            commands::wallet_viewer::wallet_viewer_read_ledger_address,
            commands::wallet_viewer::wallet_viewer_read_trezor_address,
            commands::wallet_viewer::wallet_viewer_list_xpubs,
            commands::wallet_viewer::wallet_viewer_add_xpub,
            commands::wallet_viewer::wallet_viewer_remove_xpub,
            commands::wallet_viewer::wallet_viewer_get_bitcoin_balances,
            commands::backup::export_workspace_backup,
            commands::backup_key::backup_key_status,
            commands::backup_key::begin_backup_key,
            commands::backup_key::confirm_backup_key,
            commands::backup_key::cancel_backup_key,
            commands::backup_key::restore_backup_key,
            commands::backup_key_remote::backup_key_status_remote,
            commands::backup_key_remote::begin_backup_key_remote,
            commands::backup_key_remote::confirm_backup_key_remote,
            commands::backup_key_remote::restore_backup_key_remote,
            commands::backup_remote::connect_backup_account,
            commands::backup_remote::cancel_backup_login,
            commands::backup_remote::disconnect_backup_account,
            commands::backup_arca::get_backup_config,
            commands::backup_arca::save_backup_folder,
            commands::backup_arca::run_encrypted_backup,
            commands::backup_arca::list_encrypted_backups,
            commands::backup_arca::restore_encrypted_backup,
            commands::backup_arca::encrypted_restore_pending,
            commands::backup_arca::restart_after_restore,
            commands::backup_arca::list_foreign_encrypted_backups,
            commands::backup_arca::ignore_foreign_encrypted_backups,
            commands::backup_data_remote::run_encrypted_backup_remote,
            commands::backup_data_remote::list_encrypted_backups_remote,
            commands::backup_data_remote::list_foreign_encrypted_backups_remote,
            commands::backup_data_remote::ignore_foreign_encrypted_backups_remote,
            commands::backup_data_remote::restore_encrypted_backup_remote,
            commands::backup_data_remote::remote_backup_progress,
            commands::backup_data_remote::cancel_remote_backup,
            commands::workspace_file::export_workspace_file,
            commands::workspace_file::import_workspace_file,
            commands::backup::import_workspace_backup,
            carteira::commands::tax::list_tax_rules,
            carteira::commands::tax::update_tax_rule,
            carteira::commands::tax::reset_tax_rule,
            carteira::commands::tax::sync_tax_rules,
            carteira::commands::tax::get_tax_assessment,
            carteira::commands::fund::get_funds_overview,
            carteira::commands::fund::set_fund_term,
            carteira::commands::fund::set_fund_cvm,
            carteira::commands::fund::set_fund_administrator,
            carteira::commands::fund::set_fund_structure,
            carteira::commands::fund::set_fund_estoque,
            carteira::commands::fund::refresh_fund_quotas_now,
            carteira::commands::fund::upsert_fund_quota,
            carteira::commands::fund::delete_fund_quota,
            carteira::commands::offshore::list_offshore_entities,
            carteira::commands::offshore::create_offshore_entity,
            carteira::commands::offshore::update_offshore_entity,
            carteira::commands::offshore::delete_offshore_entity,
            carteira::commands::offshore::set_offshore_update_2023,
            carteira::commands::offshore::upsert_offshore_result,
            carteira::commands::offshore::delete_offshore_result,
            carteira::commands::offshore::add_offshore_distribution,
            carteira::commands::offshore::delete_offshore_distribution,
            carteira::commands::offshore::add_offshore_capital_event,
            carteira::commands::offshore::delete_offshore_capital_event,
            carteira::commands::offshore::get_offshore_credits,
            carteira::commands::tax::get_foreign_holdings,
            carteira::commands::tax::export_foreign_holdings_csv,
            carteira::commands::tax::simulate_tax_sale,
            financas::commands::tax_payment::mark_tax_paid,
            financas::commands::tax_payment::unmark_tax_paid,
            commands::rates::get_interest_rates,
            commands::dividend_growth::get_dividend_growth,
            commands::dividend_growth::get_trailing_dividend,
            commands::reit::list_reit_fundamentals,
            commands::reit::get_reit_manual_indicators,
            commands::reit::save_reit_manual_indicators,
            carteira::commands::transaction::create_transaction,
            carteira::commands::transaction::record_crypto_swap,
            carteira::commands::transaction::suggest_crypto_swap_value,
            carteira::commands::transaction::update_transaction,
            carteira::commands::transaction::delete_transaction,
            carteira::commands::transaction::list_transactions,
            carteira::commands::transaction::get_portfolio_positions,
            carteira::commands::portfolio_summary::get_portfolio_summary,
            carteira::commands::dividend_suggestion::generate_dividend_suggestions,
            carteira::commands::dividend_suggestion::create_expected_dividend,
            carteira::commands::dividend_suggestion::list_dividend_suggestions,
            carteira::commands::dividend_suggestion::confirm_dividend_suggestion,
            carteira::commands::dividend_suggestion::discard_dividend_suggestion,
            commands::cvm_notice::list_cvm_dividend_notices,
            commands::company_filings::list_company_filings,
            carteira::commands::options::list_option_chain,
            carteira::commands::options::get_option_greeks,
            carteira::commands::options::simulate_option_strategy,
            carteira::commands::option_position::create_option_position,
            carteira::commands::option_position::list_option_positions,
            carteira::commands::option_position::close_option_position,
            carteira::commands::option_position::delete_option_position,
            carteira::commands::option_position::get_option_marks,
            carteira::commands::option_position::set_option_position_net_worth,
            carteira::commands::option_position::create_option_positions,
            carteira::commands::proventos::get_proventos_summary,
            carteira::commands::profitability::get_portfolio_profitability,
            carteira::commands::profitability::get_profitability_comparison,
            commands::backtest::run_backtest,
            financas::commands::bank_account::list_bank_accounts,
            financas::commands::bank_account::create_bank_account,
            financas::commands::bank_account::update_bank_account,
            financas::commands::bank_account::delete_bank_account,
            importacao::porquinho_estimate::stage_porquinho_yield_estimate,
            financas::commands::balance_reconciliation::preview_balance_reconciliation,
            financas::commands::balance_reconciliation::confirm_balance_reconciliation,
            financas::commands::general_transaction::list_general_transactions,
            financas::commands::general_transaction::create_general_transaction,
            financas::commands::general_transaction::update_general_transaction,
            financas::commands::general_transaction::delete_general_transaction,
            financas::commands::general_transaction::create_transfer,
            financas::commands::general_transaction::update_transfer_costs,
            financas::commands::general_transaction::suggest_fx_reference,
            financas::commands::general_transaction_category::list_general_transaction_categories,
            financas::commands::general_transaction_category::create_general_transaction_category,
            financas::commands::general_transaction_category::update_general_transaction_category,
            financas::commands::general_transaction_category::delete_general_transaction_category,
            financas::commands::liability::create_liability,
            financas::commands::liability::list_liabilities,
            financas::commands::liability::delete_liability,
            financas::commands::loan::create_borrower,
            financas::commands::loan::list_borrowers,
            financas::commands::loan::delete_borrower,
            financas::commands::loan::create_loan,
            financas::commands::loan::update_loan,
            financas::commands::loan::list_loans,
            financas::commands::loan::delete_loan,
            financas::commands::loan::register_loan_repayment,
            financas::commands::loan::delete_loan_repayment,
            financas::commands::net_worth::get_net_worth_summary,
            commands::workspace_summary::get_workspace_summary,
            commands::workspace_summary::get_workspace_profitability,
            carteira::commands::currency::get_workspace_settings,
            carteira::commands::currency::set_base_currency,
            commands::home_layout::get_home_layout,
            commands::home_layout::save_home_layout,
            carteira::commands::watchlist::list_watchlists,
            carteira::commands::watchlist::create_watchlist,
            carteira::commands::watchlist::delete_watchlist,
            carteira::commands::watchlist::list_watchlist_items,
            carteira::commands::watchlist::add_watchlist_item,
            carteira::commands::watchlist::update_watchlist_item,
            carteira::commands::watchlist::remove_watchlist_item,
            carteira::commands::watchlist::list_favorite_assets,
            carteira::commands::watchlist::toggle_favorite,
            commands::thesis_draft::build_thesis_draft,
            commands::thesis_draft::build_fii_thesis_draft,
            commands::thesis_draft::build_fund_thesis_draft,
            commands::thesis_draft::build_crypto_thesis_draft,
            commands::thesis::list_theses,
            commands::thesis::create_thesis,
            commands::thesis::update_thesis,
            commands::thesis::delete_thesis,
            commands::thesis::list_thesis_attachments,
            commands::thesis::add_thesis_attachment,
            commands::thesis::delete_thesis_attachment,
            commands::thesis::get_thesis_attachment_path,
            commands::thesis::read_thesis_attachment_spreadsheet,
            carteira::commands::property::list_asset_valuations,
            carteira::commands::property::add_asset_valuation,
            carteira::commands::property::delete_asset_valuation,
            carteira::commands::property::list_asset_attachments,
            carteira::commands::property::add_asset_attachment,
            carteira::commands::property::delete_asset_attachment,
            carteira::commands::property::get_asset_attachment_path,
            carteira::commands::property::read_asset_attachment_spreadsheet
        ])
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(|_app_handle, _event| {});
}
