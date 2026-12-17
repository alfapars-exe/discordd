//! Ported handlers, registered under the Go handler name from routes_table.rs.

pub mod health;

use crate::web::Handler;
use std::collections::HashMap;

pub fn registry() -> HashMap<&'static str, Handler> {
    let mut map: HashMap<&'static str, Handler> = HashMap::new();
    map.insert("healthHandler", health::health);
    map.insert("readyHandler", health::ready);
    map.insert("inline", health::version); // GET /api/version is the only inline route
    map.insert("Auth.Register", crate::auth::handlers::register);
    map.insert("Auth.Login", crate::auth::handlers::login);
    map.insert("Auth.Refresh", crate::auth::handlers::refresh);
    map.insert("Auth.Logout", crate::auth::handlers::logout);
    map.insert("Auth.LogoutAll", crate::auth::handlers::logout_all);
    map.insert("Auth.Me", crate::auth::handlers::me);
    map
}
