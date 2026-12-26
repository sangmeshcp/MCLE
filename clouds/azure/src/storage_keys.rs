//! Where queues and tables live in the queue and document engines. The data-plane services and
//! the storage resource provider both create them.

pub fn queue(account: &str, queue: &str) -> String {
    format!("azure-queue/{account}/{queue}")
}

/// The container listing an account's tables, one `{"TableName"}` document each.
pub fn table_registry(account: &str) -> String {
    format!("azure-tables/{account}")
}

/// The container holding a table's entities.
pub fn table(account: &str, table: &str) -> String {
    format!("azure-table/{account}/{}", table.to_ascii_lowercase())
}
