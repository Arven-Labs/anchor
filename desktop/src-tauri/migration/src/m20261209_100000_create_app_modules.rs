use sea_orm_migration::{prelude::*, schema::*};

#[derive(DeriveMigrationName)]
pub struct Migration;

// Escolha de módulos por instalação (ADR 0009). Sem chave estrangeira: a escolha vale para
// todos os workspaces. Uma linha por módulo opcional e disponível; sem nenhuma linha, a
// instalação é nova e o app mostra o onboarding.
//
// A migration só cria a tabela. Quem já usava o app antes dos módulos recebe a carga inicial em
// `db::migrate` (`modules::seed_existing_install`): a migration não distingue instalação nova de
// antiga, porque uma migration anterior insere um "Meu Workspace" em todo banco.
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
            .await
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
