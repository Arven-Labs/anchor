use sea_orm_migration::{prelude::*, schema::*};

#[derive(DeriveMigrationName)]
pub struct Migration;

// Escolha de módulos por instalação (ADR 0009). Sem chave estrangeira: a escolha vale para
// todos os workspaces. Uma linha por módulo opcional e disponível; sem nenhuma linha, a
// instalação é nova e o app mostra o onboarding.
//
// Carga inicial: quem já usa o app (já existe algum workspace) fica com tudo ligado e não vê o
// onboarding; o wallet viewer copia o estado da tabela antiga (`wallet_viewer_settings`, sem
// linha = desligado). Instalação nova (nenhum workspace) não recebe linha nenhuma.
pub const SEED_SQL: &str = "INSERT INTO app_modules (module, enabled, updated_at) \
     SELECT 'financas', 1, strftime('%Y-%m-%dT%H:%M:%SZ', 'now') WHERE EXISTS (SELECT 1 FROM workspace) \
     UNION ALL \
     SELECT 'importacao', 1, strftime('%Y-%m-%dT%H:%M:%SZ', 'now') WHERE EXISTS (SELECT 1 FROM workspace) \
     UNION ALL \
     SELECT 'alertas', 1, strftime('%Y-%m-%dT%H:%M:%SZ', 'now') WHERE EXISTS (SELECT 1 FROM workspace) \
     UNION ALL \
     SELECT 'wallet_viewer', COALESCE((SELECT enabled FROM wallet_viewer_settings LIMIT 1), 0), \
            strftime('%Y-%m-%dT%H:%M:%SZ', 'now') WHERE EXISTS (SELECT 1 FROM workspace)";

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .create_table(
                Table::create()
                    .table(AppModules::Table)
                    .if_not_exists()
                    .col(pk_auto(AppModules::Id))
                    .col(string(AppModules::Module).unique_key())
                    .col(boolean(AppModules::Enabled))
                    .col(string(AppModules::UpdatedAt))
                    .to_owned(),
            )
            .await?;
        manager.get_connection().execute_unprepared(SEED_SQL).await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager.drop_table(Table::drop().table(AppModules::Table).to_owned()).await
    }
}

#[derive(DeriveIden)]
enum AppModules {
    Table,
    Id,
    Module,
    Enabled,
    UpdatedAt,
}
