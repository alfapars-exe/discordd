//! Route table types. The table itself (`routes_table.rs`) is generated from the
//! Go registrations by `tools/gen-routes.mjs`, so the two cannot drift by hand.

/// The middleware gate a Go route is wrapped in (server/init_routes.go).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gate {
    /// Registered without an auth wrapper; the handler decides.
    Public,
    /// `d.auth` / `d.timedVoiceToken`: AuthMiddleware.Require.
    Auth,
    /// `d.authServer`: auth, then server membership.
    AuthServer,
    /// `d.authServerPerm(perm, ...)`: auth, membership, then a server permission.
    AuthServerPerm(&'static str),
    /// `d.authAdmin`: auth, then platform admin.
    AuthAdmin,
}

/// Per-route rate limiters layered on top of the gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RateLimit {
    DeviceEnum,
    Refresh,
}

#[derive(Debug)]
pub struct Route {
    pub method: &'static str,
    pub pattern: &'static str,
    pub gate: Gate,
    pub rate_limit: Option<RateLimit>,
    /// The Go handler, e.g. "Auth.Login"; the key Rust handlers register under.
    pub handler: &'static str,
    /// Listed in server/testdata/routes.golden.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "used as the auth and domain handlers are ported")
    )]
    pub golden: bool,
}

/// The routes whose handler takes over the connection the gates read on
/// (`web::Ctx::conn`), so the request checks out of the pool once. The table
/// is generated from the Go registrations, which have no such notion, so the
/// flag is kept here by method and pattern.
///
/// Every other handler gets no connection: `web::gate` returns it to the
/// pool first. A route may be listed only if its handler
/// - takes `ctx.conn` before its first await and passes it down,
/// - never checks out a second connection while it holds this one (as many
///   such requests as the pool has connections would wait for each other,
///   and the server with them, until the pool gives up after 30 s), and
/// - waits on nothing but the database until the connection is dropped: no
///   request body, no file, no outbound call, no WebSocket.
pub const GATE_CONN: &[(&str, &str)] = &[
    ("GET", "/api/servers"),
    ("GET", "/api/servers/{serverId}/channels/{id}/messages"),
];

impl Route {
    /// Whether the gates' connection goes on to this route's handler.
    pub fn gate_conn(&self) -> bool {
        GATE_CONN.contains(&(self.method, self.pattern))
    }
}

#[cfg(test)]
mod tests {
    use super::{GATE_CONN, Gate};
    use crate::routes_table::ROUTES;

    #[test]
    fn the_gate_connection_goes_to_the_listed_read_routes_only() {
        let flagged: Vec<_> = ROUTES.iter().filter(|r| r.gate_conn()).collect();
        // Every entry names exactly one route.
        assert_eq!(flagged.len(), GATE_CONN.len());
        let handlers: Vec<&str> = flagged.iter().map(|r| r.handler).collect();
        assert_eq!(handlers, ["Server.ListMyServers", "Message.List"]);
        for r in flagged {
            // A body is read at the client's pace, and a public route's
            // gates check nothing out.
            assert_eq!(r.method, "GET", "{}", r.pattern);
            assert_ne!(r.gate, Gate::Public, "{}", r.pattern);
        }
        // The WebSocket upgrade and the bodies of the two flagged paths'
        // other methods stay without one.
        for (method, pattern) in [
            ("GET", "/ws"),
            ("POST", "/api/servers"),
            ("POST", "/api/servers/{serverId}/channels/{id}/messages"),
        ] {
            let route = ROUTES
                .iter()
                .find(|r| r.method == method && r.pattern == pattern)
                .unwrap_or_else(|| panic!("{method} {pattern}"));
            assert!(!route.gate_conn(), "{method} {pattern}");
        }
    }

    #[test]
    fn table_covers_the_golden_route_set() {
        let golden = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../server/testdata/routes.golden"
        ))
        .unwrap();
        let want: Vec<&str> = golden
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .collect();
        assert_eq!(ROUTES.iter().filter(|r| r.golden).count(), want.len());
        for line in want {
            assert!(
                ROUTES
                    .iter()
                    .any(|r| r.golden && format!("{} {}", r.method, r.pattern) == line),
                "missing {line}"
            );
        }
        assert!(ROUTES.iter().any(|r| r.rate_limit.is_some()));
    }
}
