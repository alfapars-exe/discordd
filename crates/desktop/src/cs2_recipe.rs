//! The one address a Counter-Strike 2 join may open. Port of
//! electron/cs2-join-contract.ts.
//!
//! Layout of the ids: ValveSoftware/GameNetworkingSockets,
//! include/steam/steamclientpublic.h.
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

const LOBBY: u64 = 1 << 18;
const LOBBY_ALLOWED: u64 = LOBBY | 1 << 17 | 0xfff;

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Recipe {
    adapter: String,
    lobby_id: String,
    inviter_id: String,
}

/// An object with exactly the fields of `T`. serde alone would also take a
/// list of their values.
pub fn record<T: DeserializeOwned>(value: &Value) -> Option<T> {
    value.is_object().then(|| T::deserialize(value).ok())?
}

enum Kind {
    Lobby,
    Person,
}

/// A public Steam id in its only spelling: plain decimal, no leading zero.
fn is_steam_id(text: &str, kind: &Kind) -> bool {
    if text.starts_with('0') || !text.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let Ok(id) = text.parse::<u64>() else {
        return false;
    };
    let (universe, sort) = (id >> 56, id >> 52 & 0xf);
    let (instance, account) = (id >> 32 & 0xf_ffff, id & 0xffff_ffff);
    universe == 1
        && account != 0
        && match kind {
            Kind::Person => sort == 1 && instance == 1,
            // Clan and reserved flags are not for this adapter.
            Kind::Lobby => sort == 8 && instance & LOBBY != 0 && instance & !LOBBY_ALLOWED == 0,
        }
}

/// The server sends two ids, never an address.
pub fn steam_uri(recipe: &Value) -> Option<String> {
    let recipe: Recipe = record(recipe)?;
    let valid = recipe.adapter == "cs2-steam"
        && is_steam_id(&recipe.lobby_id, &Kind::Lobby)
        && is_steam_id(&recipe.inviter_id, &Kind::Person);
    valid.then(|| {
        format!(
            "steam://joinlobby/730/{}/{}",
            recipe.lobby_id, recipe.inviter_id
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn id(sort: u64, instance: u64, account: u64, universe: u64) -> String {
        (universe << 56 | sort << 52 | instance << 32 | account).to_string()
    }

    fn uri(lobby: &str, inviter: &str) -> Option<String> {
        steam_uri(&json!({ "adapter": "cs2-steam", "lobbyId": lobby, "inviterId": inviter }))
    }

    /// The server, the client and both shells agree on this list.
    #[test]
    fn the_shared_list_of_invites() {
        let rows: Vec<Value> =
            serde_json::from_str(include_str!("../../../testdata/cs2-join-parity.json"))
                .expect("list");
        assert!(rows.len() >= 30);
        for row in rows {
            let invite = row["invite"].as_str().expect("invite");
            let ids = invite
                .strip_prefix("steam://joinlobby/730/")
                .and_then(|rest| rest.split_once('/'));
            let built = ids.and_then(|(lobby, inviter)| uri(lobby, inviter));
            let valid = row["valid"] == true;
            assert_eq!(built.as_deref() == Some(invite), valid, "{}", row["name"]);
        }
    }

    #[test]
    fn ids_are_public_whole_and_of_the_right_kind() {
        let (lobby, person) = (id(8, LOBBY, 123, 1), id(1, 1, 123, 1));
        assert!(uri(&lobby, &person).is_some());
        assert!(uri(&id(8, LOBBY_ALLOWED, 0xffff_ffff, 1), &person).is_some());
        for bad in [
            id(1, 1, 123, 1),
            id(7, 0, 123, 1),
            id(8, 0, 123, 1),
            id(8, 1 << 19, 123, 1),
            id(8, 1 << 17, 123, 1),
            id(8, LOBBY | 0x1000, 123, 1),
            id(8, LOBBY, 0, 1),
            id(8, LOBBY, 1, 0),
            id(8, LOBBY, 1, 2),
            id(8, LOBBY, 1, 255),
            String::new(),
            "0".into(),
            format!("0{lobby}"),
            format!("+{lobby}"),
            format!("{lobby}\n"),
            "18446744073709551616".into(),
            "9".repeat(5000),
            "１２３".into(),
        ] {
            assert_eq!(uri(&bad, &person), None, "{bad}");
        }
        for bad in [
            id(8, LOBBY, 123, 1),
            id(3, 1, 123, 1),
            id(1, 0, 123, 1),
            id(1, 2, 123, 1),
            id(1, 1, 0, 1),
            id(1, 1, 1, 2),
        ] {
            assert_eq!(uri(&lobby, &bad), None, "{bad}");
        }
    }

    #[test]
    fn a_recipe_carries_nothing_else() {
        let (lobby, person) = (id(8, LOBBY, 123, 1), id(1, 1, 123, 1));
        for bad in [
            json!(null),
            json!([]),
            json!(["cs2-steam", lobby, person]),
            json!(format!("steam://joinlobby/730/{lobby}/{person}")),
            json!({ "adapter": "other", "lobbyId": lobby, "inviterId": person }),
            json!({ "adapter": "cs2-steam", "lobbyId": lobby }),
            json!({ "adapter": "cs2-steam", "lobbyId": lobby, "inviterId": person, "args": "-x" }),
            json!({ "adapter": "cs2-steam", "lobbyId": lobby.parse::<u64>().expect("id"), "inviterId": person }),
        ] {
            assert_eq!(steam_uri(&bad), None, "{bad}");
        }
    }
}
