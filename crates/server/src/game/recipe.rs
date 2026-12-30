//! models/game_join_recipe.go: the fixed CS2 Steam join recipe. It holds a
//! lobby and an inviter Steam id only, never a launch URL or a command.

use crate::gojson::{self, Value};

pub const CS2_CANONICAL_GAME_ID: &str = "steam:730";
pub const CS2_STEAM_ADAPTER: &str = "cs2-steam";

/// models.CS2SteamJoinRecipe.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Recipe {
    pub adapter: String,
    pub lobby_id: String,
    pub inviter_id: String,
}

impl Recipe {
    /// Its JSON, in struct order.
    pub fn to_json(&self) -> String {
        crate::goresp::Obj::new()
            .str("adapter", &self.adapter)
            .str("lobbyId", &self.lobby_id)
            .str("inviterId", &self.inviter_id)
            .finish()
    }

    /// CS2SteamJoinRecipe.Validate.
    pub fn valid(&self) -> bool {
        self.adapter == CS2_STEAM_ADAPTER
            && valid_steam_id(&self.lobby_id, true)
            && valid_steam_id(&self.inviter_id, false)
    }
}

/// validCS2SteamID: a canonical decimal SteamID64 in the public universe,
/// a lobby (chat kind, lobby flag, no other instance bits but the MMS flag
/// and the low 12) or an individual desktop account.
fn valid_steam_id(raw: &str, lobby: bool) -> bool {
    if raw.is_empty() || raw.len() > 20 || raw.starts_with('0') {
        return false;
    }
    if !raw.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let Ok(value) = raw.parse::<u64>() else {
        return false;
    };
    let universe = value >> 56;
    let kind = (value >> 52) & 15;
    let instance = (value >> 32) & ((1 << 20) - 1);
    let account = value & ((1 << 32) - 1);
    if universe != 1 || account == 0 {
        return false;
    }
    if !lobby {
        return kind == 1 && instance == 1;
    }
    const LOBBY_FLAG: u64 = 1 << 18;
    const ALLOWED: u64 = LOBBY_FLAG | (1 << 17) | 0xfff;
    kind == 8 && instance & LOBBY_FLAG != 0 && instance & !ALLOWED == 0
}

/// ParseCS2SteamInvite: the exact `steam://joinlobby/730/{lobby}/{inviter}`
/// grammar.
#[cfg(test)]
pub fn parse_invite(raw: &str) -> Option<Recipe> {
    const PREFIX: &str = "steam://joinlobby/730/";
    if raw.len() > 64 || !raw.starts_with(PREFIX) {
        return None;
    }
    let pieces: Vec<&str> = raw[PREFIX.len()..].split('/').collect();
    if pieces.len() != 2 {
        return None;
    }
    let recipe = Recipe {
        adapter: CS2_STEAM_ADAPTER.into(),
        lobby_id: pieces[0].into(),
        inviter_id: pieces[1].into(),
    };
    recipe.valid().then_some(recipe)
}

/// DecodeCS2SteamJoinRecipe: at most 256 bytes, exactly the three keys
/// (case-sensitive, as map keys), a strict decode with no unknown field,
/// a valid recipe and nothing after it.
pub fn decode(raw: &[u8]) -> Option<Recipe> {
    if raw.len() > 256 {
        return None;
    }
    let Some(Value::Object(members)) = gojson::parse_document(raw) else {
        return None;
    };
    let mut keys: Vec<&str> = members.iter().map(|(k, _)| k.as_str()).collect();
    keys.sort_unstable();
    keys.dedup();
    if keys.len() != 3
        || keys
            .iter()
            .any(|k| !matches!(*k, "adapter" | "lobbyId" | "inviterId"))
    {
        return None;
    }
    let mut recipe = Recipe::default();
    for (key, value) in members {
        let dst = match key.as_str() {
            "adapter" => &mut recipe.adapter,
            "lobbyId" => &mut recipe.lobby_id,
            _ => &mut recipe.inviter_id,
        };
        match value {
            Value::Null => {}
            Value::Str(s) => *dst = s,
            _ => return None,
        }
    }
    recipe.valid().then_some(recipe)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_parity_matrix() {
        let raw = include_str!("../../../../testdata/cs2-join-parity.json");
        let Some(Value::Array(cases)) = gojson::parse_document(raw.as_bytes()) else {
            panic!("matrix");
        };
        assert!(cases.len() >= 30);
        for case in cases {
            let Value::Object(fields) = case else {
                panic!("case")
            };
            let get = |k: &str| fields.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
            let Some(Value::Str(invite)) = get("invite") else {
                panic!("invite")
            };
            let valid = get("valid") == Some(Value::Bool(true));
            let parsed = parse_invite(&invite);
            assert_eq!(parsed.is_some(), valid, "{invite}");
            if let Some(r) = parsed {
                assert_eq!(
                    format!("steam://joinlobby/730/{}/{}", r.lobby_id, r.inviter_id),
                    invite
                );
                assert_eq!(decode(r.to_json().as_bytes()), Some(r));
            }
        }
    }

    #[test]
    fn strict_decoding() {
        for raw in [
            "null",
            "[]",
            r#"{"Adapter":"cs2-steam","lobbyId":"1","inviterId":"1"}"#,
            r#"{"adapter":"cs2-steam","lobbyId":123,"inviterId":"1"}"#,
            r#"{"adapter":"cs2-steam","lobbyId":"1","inviterId":"1","url":"steam://run/730"}"#,
            r#"{"adapter":"other","lobbyId":"1","inviterId":"1"}"#,
            "{} {}",
        ] {
            assert!(decode(raw.as_bytes()).is_none(), "{raw}");
        }
        let ok = r#"{"adapter":"cs2-steam","inviterId":"76561197960265729","lobbyId":"109212290963734529"}"#;
        assert!(decode(ok.as_bytes()).is_some());
    }
}
