use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

/// Cura de dados (P32 b e c). `general_transactions.category_id` não tem FK, e um lançamento que aponta para uma
/// categoria que não existe mais, ou que é de outro workspace, faz o arquivo exportado do workspace não importar.
/// O UPDATE solta esses lançamentos (`category_id` nulo, o mesmo estado que o apagar de hoje produz). Irreversível: o
/// id morto se perde, então `down` não faz nada.
pub const CURE_SQL: &str = "UPDATE general_transactions SET category_id = NULL \
     WHERE category_id IS NOT NULL \
     AND NOT EXISTS (SELECT 1 FROM general_transaction_categories c \
                     WHERE c.id = general_transactions.category_id \
                     AND c.workspace_id = general_transactions.workspace_id)";

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager.get_connection().execute_unprepared("SELECT 1").await?;
        Ok(())
    }

    async fn down(&self, _manager: &SchemaManager) -> Result<(), DbErr> {
        Ok(())
    }
}
