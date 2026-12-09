//! `SeaORM` Entity, hand-written to match the generated style (see `wallet_viewer_settings.rs`).
//!
//! Escolha de módulos **por instalação** (ADR 0009): uma linha por módulo opcional e disponível.
//! Sem nenhuma linha, a instalação é nova e o app mostra o onboarding.

use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Eq, Serialize, Deserialize)]
#[sea_orm(table_name = "app_modules")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i32,
    #[sea_orm(unique)]
    pub module: String,
    pub enabled: bool,
    pub updated_at: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
