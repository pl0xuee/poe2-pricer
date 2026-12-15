//! Mod text → trade stat id matching, and base type index (owner: parser agent).

use crate::model::Item;

pub struct StatIndex {}

impl StatIndex {
    /// Build from the raw JSON of `/api/trade2/data/stats`.
    pub fn from_trade_json(_stats_json: &str) -> anyhow::Result<Self> {
        todo!("parser agent")
    }

    /// Fill `stat_id` and `stat_value` for each mod in `item`.
    pub fn match_item(&self, _item: &mut Item) {
        todo!("parser agent")
    }

    /// Human text of a stat id ("# to maximum Life"), for labels.
    pub fn text_of(&self, _stat_id: &str) -> Option<&str> {
        todo!("parser agent")
    }
}

pub(crate) struct BaseIndexInner {}

impl BaseIndexInner {
    pub(crate) fn from_trade_json(_items_json: &str) -> anyhow::Result<Self> {
        todo!("parser agent")
    }
    pub(crate) fn resolve_base(&self, _item: &mut Item) {
        todo!("parser agent")
    }
    pub(crate) fn is_base(&self, _name: &str) -> bool {
        todo!("parser agent")
    }
    pub(crate) fn category_for(&self, _item: &Item) -> Option<String> {
        todo!("parser agent")
    }
}
