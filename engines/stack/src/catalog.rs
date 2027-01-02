//! Providers that a template language offers to other front ends of the same resource types.

use crate::provider::ResourceProvider;
use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

// Providers hold no state of their own, so one catalogue serves every instance in a process.
static PUBLISHED: RwLock<BTreeMap<String, Arc<dyn ResourceProvider>>> =
    RwLock::new(BTreeMap::new());

pub fn publish(type_name: &str, provider: Arc<dyn ResourceProvider>) {
    if let Ok(mut all) = PUBLISHED.write() {
        all.insert(type_name.to_string(), provider);
    }
}

pub fn published(type_name: &str) -> Option<Arc<dyn ResourceProvider>> {
    PUBLISHED.read().ok()?.get(type_name).cloned()
}
