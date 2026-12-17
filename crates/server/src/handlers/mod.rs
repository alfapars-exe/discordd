//! Ported handlers, registered under the Go handler name from routes_table.rs.

pub mod health;

use crate::web::Handler;
use std::collections::HashMap;

pub fn registry() -> HashMap<&'static str, Handler> {
    let mut map: HashMap<&'static str, Handler> = HashMap::new();
    map.insert("healthHandler", health::health);
    map.insert("readyHandler", health::ready);
    map.insert("inline", health::version); // GET /api/version is the only inline route
    map
}
