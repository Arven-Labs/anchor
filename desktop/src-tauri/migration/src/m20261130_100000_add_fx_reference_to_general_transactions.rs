use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

// Taxa de referência usada para estimar o spread de uma transferência entre moedas: unidades da moeda de destino
// por 1 da de origem (a mesma unidade da taxa efetiva, entrada ÷ saída). Fica só na perna de saída da transferência
// (a linha cujo `id` é o `transfer_id`). Informação, nunca lançamento: o spread já está dentro de `valor_entrada`.
// Nulo = sem referência (todas as linhas que já existem, transferências na mesma moeda e linhas que não são perna).
#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared("ALTER TABLE general_transactions ADD COLUMN fx_reference_rate REAL")
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared("ALTER TABLE general_transactions DROP COLUMN fx_reference_rate")
            .await?;
        Ok(())
    }
}
