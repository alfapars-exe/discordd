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
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "used as the auth and domain handlers are ported")
    )]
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

#[cfg(test)]
mod tests {
    use crate::routes_table::ROUTES;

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
