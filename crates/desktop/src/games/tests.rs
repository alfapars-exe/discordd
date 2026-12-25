//! The rules of electron/registered-games*.test.ts.
use super::*;
use crate::files::test_dir;
use std::sync::Condvar;

/// A computer whose files, programs and clock the test sets.
#[derive(Default)]
struct Fake {
    now: Mutex<Option<OffsetDateTime>>,
    availability: Mutex<Option<Availability>>,
    /// None: the list of programs cannot be read.
    programs: Mutex<Option<Vec<Process>>>,
    scans: Mutex<Vec<Vec<String>>>,
    probes: Gate,
    looks: Gate,
}

/// Holds the calls that pass while it is shut.
#[derive(Default)]
struct Gate {
    state: Mutex<(bool, usize)>,
    changed: Condvar,
}

impl Gate {
    fn pass(&self) {
        let mut state = self.state.lock().expect("lock");
        state.1 += 1;
        while state.0 {
            state = self.changed.wait(state).expect("wait");
        }
    }

    fn shut(&self, shut: bool) {
        self.state.lock().expect("lock").0 = shut;
        self.changed.notify_all();
    }

    fn passed(&self) -> usize {
        self.state.lock().expect("lock").1
    }
}

impl Machine for Arc<Fake> {
    fn probe(&self, _: &Path) -> Availability {
        self.probes.pass();
        (*self.availability.lock().expect("lock")).unwrap_or(Availability::Available)
    }

    fn scan(&self, names: &[String]) -> Result<Vec<Process>, String> {
        self.scans.lock().expect("lock").push(names.to_vec());
        self.looks.pass();
        let programs = self.programs.lock().expect("lock").clone();
        programs.ok_or_else(|| "no list".into())
    }

    fn now(&self) -> OffsetDateTime {
        (*self.now.lock().expect("lock")).unwrap_or(OffsetDateTime::UNIX_EPOCH)
    }
}

impl Fake {
    fn run(&self, programs: &[(&str, Option<&str>)]) {
        let programs = programs.iter().map(|(name, path)| Process {
            name: (*name).into(),
            path: path.map(Into::into),
        });
        *self.programs.lock().expect("lock") = Some(programs.collect());
    }

    fn at(&self, time: &str) {
        *self.now.lock().expect("lock") = parse_time(time);
    }

    fn found(&self, availability: Availability) {
        *self.availability.lock().expect("lock") = Some(availability);
    }

    fn scans(&self) -> usize {
        self.scans.lock().expect("lock").len()
    }
}

const GAME: &str = r"C:\Games\game.exe";

struct Set {
    dir: PathBuf,
    file: PathBuf,
    fake: Arc<Fake>,
    games: Games,
}

impl Drop for Set {
    fn drop(&mut self) {
        self.games.dispose();
        self.fake.probes.shut(false);
        self.fake.looks.shut(false);
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Set {
    fn new() -> Self {
        let dir = test_dir("games");
        let file = dir.join("registered-games.json");
        let fake = Arc::new(Fake::default());
        fake.run(&[]);
        let games = Games::new(file.clone(), Arc::clone(&fake));
        Self {
            dir,
            file,
            fake,
            games,
        }
    }

    fn reload(&self) -> Games {
        Games::new(self.file.clone(), Arc::clone(&self.fake))
    }

    fn saved(&self) -> Value {
        serde_json::from_slice(&std::fs::read(&self.file).expect("file")).expect("json")
    }

    /// Waits, in real time, for work on other threads.
    async fn until(&self, what: &str, test: impl Fn() -> bool) {
        for _ in 0..500 {
            if test() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("timed out: {what}");
    }

    async fn game_is(&self, name: Option<&str>) {
        for _ in 0..500 {
            let activity = self.games.activity().await;
            if activity.game.as_ref().map(|g| g.name.as_str()) == name {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the activity never became {name:?}");
    }

    async fn settled(&self) {
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
}

#[tokio::test]
async fn games_are_private_and_the_page_sees_no_path() {
    let set = Set::new();
    set.fake.at("2026-10-24T10:00:00Z");
    let added = set
        .games
        .add(r"C:\Games\SampleGame.exe")
        .await
        .expect("add");
    assert_eq!(added.display_name, "SampleGame");
    assert_eq!(added.running, None);
    assert!(!added.share_allowed && !added.overlay_allowed);
    assert_eq!(added.join_adapter, JoinAdapter::None);
    set.fake
        .run(&[("samplegame.exe", Some(r"\\?\c:\games\SAMPLEGAME.exe"))]);

    let active = set.games.snapshot().await.expect("snapshot");
    assert_eq!(active.detection, "available");
    assert_eq!(active.games[0].running, Some(true));
    let seen = |s: &Snapshot| s.games[0].last_seen_at.clone().expect("seen");
    assert_eq!(seen(&active), "2026-10-24T10:00:00.000Z");
    let shown = active.answer();
    assert!(!shown.to_string().contains("Games"), "{shown}");
    assert_eq!(
        shown,
        json!({
            "detection": "available", "overlaySupport": "unavailable", "backgroundDetectionEnabled": false,
            "games": [{ "id": added.id, "displayName": "SampleGame", "executableName": "SampleGame.exe",
                "shareAllowed": false, "joinAdapter": "none", "overlayAllowed": false,
                "availability": "available", "running": true, "lastSeenAt": "2026-10-24T10:00:00.000Z" }],
        })
    );
    // Written at most once a minute.
    set.fake.at("2026-10-24T10:00:59Z");
    let soon = set.games.snapshot().await.expect("snapshot");
    assert_eq!(seen(&soon), "2026-10-24T10:00:00.000Z");
    set.fake.at("2026-10-24T10:01:00Z");
    let later = set.games.snapshot().await.expect("snapshot");
    assert_eq!(seen(&later), "2026-10-24T10:01:00.000Z");

    assert_eq!(set.games.set_sharing(&added.id, true).await, Ok(true));
    assert_eq!(
        set.saved(),
        json!({ "version": 1, "backgroundDetectionEnabled": false, "games": [{
            "id": added.id, "executablePath": r"C:\Games\SampleGame.exe", "displayName": "SampleGame",
            "shareAllowed": true, "joinAdapter": "none", "overlayAllowed": false,
            "lastSeenAt": "2026-10-24T10:01:00.000Z" }] })
    );
    assert_eq!(set.games.remove(&added.id).await, Ok(true));
    assert_eq!(set.games.remove(&added.id).await, Ok(false));
    let scans = set.fake.scans();
    assert_eq!(set.games.snapshot().await.expect("snapshot").games, []);
    assert_eq!(set.fake.scans(), scans, "nothing to look for");
}

#[tokio::test]
async fn only_a_file_that_is_there_and_is_a_program_is_added_and_once() {
    let set = Set::new();
    let long = format!(r"C:\{}.exe", "x".repeat(1024));
    for bad in [
        "",
        r"relative\game.exe",
        r"C:game.exe",
        r"C:\Games\readme.txt",
        &long,
    ] {
        let error = set.games.add(bad).await.expect_err(bad);
        assert_eq!(error, "A selected Windows executable is required.");
    }
    set.fake.found(Availability::Missing);
    let error = set.games.add(GAME).await.expect_err("missing");
    assert!(error.contains("missing or cannot be verified"));
    set.fake.found(Availability::Available);
    let added = set.games.add(GAME).await.expect("add");
    let again = set.games.add(r"c:\Other\..\GAMES\Game.EXE").await;
    assert_eq!(again.expect("again").id, added.id);

    for found in [Availability::Missing, Availability::Unreadable] {
        set.fake.found(found);
        let game = &set.games.snapshot().await.expect("snapshot").games[0];
        assert_eq!((game.availability, game.running), (found, None));
    }
    assert_eq!(set.fake.scans(), 0);
    set.fake.found(Availability::Available);
    for n in 1..MAX_GAMES {
        set.games
            .add(&format!(r"C:\Games\{n}.exe"))
            .await
            .expect("add");
    }
    let error = set.games.add(r"C:\Games\more.exe").await;
    assert_eq!(
        error.expect_err("full"),
        "At most 32 games can be registered."
    );
}

#[tokio::test]
async fn running_needs_the_exact_path_and_doubt_stays_doubt() {
    let set = Set::new();
    set.games.add(r"C:\GameA\game.exe").await.expect("add");
    set.games.add(r"C:\GameB\game.exe").await.expect("add");
    let running = async || {
        let snapshot = set.games.snapshot().await.expect("snapshot");
        let running: Vec<_> = snapshot.games.iter().map(|g| g.running).collect();
        (snapshot.detection, running)
    };
    set.fake.run(&[("game.exe", Some(r"C:\GameB\game.exe"))]);
    assert_eq!(
        running().await,
        ("available", vec![Some(false), Some(true)])
    );
    assert_eq!(set.fake.scans.lock().expect("lock")[0], ["game.exe"]);
    set.fake.run(&[("game.exe", None)]);
    assert_eq!(running().await, ("available", vec![None, None]));
    *set.fake.programs.lock().expect("lock") = None;
    assert_eq!(running().await, ("unavailable", vec![None, None]));
}

#[tokio::test]
async fn a_damaged_file_is_refused_and_left_alone() {
    let game = |change: Value| {
        let mut row =
            json!({ "id": "12345678-1234-1234-1234-123456789012", "executablePath": GAME });
        for (key, value) in change.as_object().expect("object") {
            row[key] = value.clone();
        }
        row
    };
    let file = |games: Value| json!({ "version": 1, "games": games }).to_string();
    let many = |n: usize| file((0..n).map(|_| game(json!({}))).collect());
    for (text, error) in [
        ("not-json".into(), INVALID),
        ("[]".into(), INVALID),
        (json!({ "version": 2, "games": [] }).to_string(), INVALID),
        (json!({ "version": 1 }).to_string(), INVALID),
        (
            json!({ "version": 1, "games": [], "backgroundDetectionEnabled": 1 }).to_string(),
            INVALID,
        ),
        (file(json!([5])), INVALID),
        (file(json!([game(json!({ "id": "x" }))])), INVALID),
        (
            file(json!([game(json!({ "executablePath": "game.exe" }))])),
            INVALID,
        ),
        (
            file(json!([game(json!({ "executablePath": r"C:\a.txt" }))])),
            INVALID,
        ),
        (many(MAX_GAMES + 1), TOO_MANY),
        ("x".repeat(70 * 1024), TOO_LARGE),
    ] {
        let set = Set::new();
        std::fs::write(&set.file, &text).expect("write");
        assert_eq!(set.games.add(GAME).await.expect_err("refused"), error);
        assert_eq!(set.games.snapshot().await.expect_err("refused"), error);
        assert_eq!(set.games.set_background(true).await, Err(error.into()));
        assert!(!set.games.activity().await.enabled);
        assert_eq!(std::fs::read_to_string(&set.file).expect("read"), text);
    }
    // Lesser faults fall back to the careful choice.
    let set = Set::new();
    let odd = game(
        json!({ "displayName": "a/b", "shareAllowed": 1, "joinAdapter": "x",
        "overlayAllowed": "true", "lastSeenAt": "yesterday", "more": 1 }),
    );
    std::fs::write(&set.file, file(json!([odd]))).expect("write");
    let game = &set.games.snapshot().await.expect("snapshot").games[0];
    assert_eq!(game.display_name, "game");
    assert_eq!(game.join_adapter, JoinAdapter::None);
    assert_eq!(game.last_seen_at, None);
    assert!(!game.share_allowed && !game.overlay_allowed);
}

#[tokio::test]
async fn a_failed_save_changes_nothing() {
    let set = Set::new();
    let blocked = set.dir.join("registered-games.json.tmp");
    std::fs::create_dir(&blocked).expect("block");
    assert_eq!(set.games.add(GAME).await.expect_err("save"), UNSAVED);
    assert_eq!(set.games.snapshot().await.expect("snapshot").games, []);
    std::fs::remove_dir(&blocked).expect("unblock");
    let id = set.games.add(GAME).await.expect("add").id;
    std::fs::create_dir(&blocked).expect("block");
    assert_eq!(
        set.games.set_name(&id, "New".into()).await,
        Err(UNSAVED.into())
    );
    assert_eq!(set.games.set_sharing(&id, true).await, Err(UNSAVED.into()));
    let adapter = set.games.set_join_adapter(&id, JoinAdapter::Cs2Steam);
    assert_eq!(adapter.await, Err(UNSAVED.into()));
    assert_eq!(set.games.set_background(true).await, Err(UNSAVED.into()));
    assert_eq!(set.games.remove(&id).await, Err(UNSAVED.into()));
    let snapshot = set.games.snapshot().await.expect("snapshot");
    assert!(!snapshot.background_detection_enabled);
    let game = &snapshot.games[0];
    assert_eq!(game.display_name, "game");
    assert!(!game.share_allowed);
    assert_eq!(game.join_adapter, JoinAdapter::None);
}

#[tokio::test]
async fn background_detection_is_a_choice_that_is_kept() {
    let set = Set::new();
    set.games.initialize().await.expect("start");
    set.games.add(GAME).await.expect("add");
    set.settled().await;
    assert_eq!(set.fake.scans(), 0);
    assert_eq!(set.games.set_background(true).await, Ok(true));
    set.until("the first look", || set.fake.scans() == 1).await;
    assert_eq!(set.games.set_background(true).await, Ok(true));
    set.games.dispose();
    assert_eq!(set.games.set_background(true).await, Ok(false));
    assert_eq!(set.games.snapshot().await, Err(STOPPED.into()));

    let again = set.reload();
    again.initialize().await.expect("start");
    set.until("the look after a restart", || set.fake.scans() == 2)
        .await;
    assert_eq!(again.set_background(false).await, Ok(true));
    assert_eq!(set.saved()["backgroundDetectionEnabled"], false);
    again.dispose();
}

#[tokio::test(start_paused = true)]
async fn it_looks_every_30_seconds() {
    let set = Set::new();
    set.games.add(GAME).await.expect("add");
    set.games.set_background(true).await.expect("on");
    // The clock stands still, or jumps to the next timer when all is idle.
    tokio::time::sleep(Duration::from_secs(29)).await;
    assert_eq!(set.fake.scans(), 1);
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(set.fake.scans(), 2);
    tokio::time::sleep(Duration::from_secs(60)).await;
    assert_eq!(set.fake.scans(), 4);
    set.games.set_background(false).await.expect("off");
    tokio::time::sleep(Duration::from_secs(120)).await;
    assert_eq!(set.fake.scans(), 4);
}

#[tokio::test]
async fn looks_are_shared_and_a_look_a_person_asked_for_survives_the_choice() {
    let set = Set::new();
    set.games.add(GAME).await.expect("add");
    set.fake.run(&[("game.exe", Some(GAME))]);
    set.fake.looks.shut(true);
    set.games.set_background(true).await.expect("on");
    set.until("the look", || set.fake.looks.passed() == 1).await;
    let asked = tokio::spawn({
        let games = set.games.clone();
        async move { games.snapshot().await }
    });
    set.settled().await;
    let stopping = tokio::spawn({
        let games = set.games.clone();
        async move { games.set_background(false).await }
    });
    set.settled().await;
    set.fake.looks.shut(false);
    assert_eq!(stopping.await.expect("task"), Ok(true));
    let asked = asked.await.expect("task").expect("snapshot");
    assert_eq!(asked.games[0].running, Some(true));
    assert_eq!(set.fake.scans(), 1);
}

#[tokio::test]
async fn a_look_in_the_background_ends_with_the_consent() {
    let set = Set::new();
    set.games.add(GAME).await.expect("add");
    for off in [true, false] {
        set.fake.probes.shut(true);
        let before = set.fake.probes.passed();
        set.games.set_background(true).await.expect("on");
        set.until("the probe", || set.fake.probes.passed() > before)
            .await;
        let stopping = tokio::spawn({
            let games = set.games.clone();
            async move {
                if off {
                    games.set_background(false).await.expect("off");
                } else {
                    games.dispose();
                }
            }
        });
        set.settled().await;
        set.fake.probes.shut(false);
        stopping.await.expect("task");
        set.settled().await;
        assert_eq!(set.fake.scans(), 0);
    }
}

#[tokio::test]
async fn the_activity_needs_every_consent_and_is_no_look_itself() {
    let set = Set::new();
    set.fake.run(&[
        ("beta.exe", Some(r"C:\Games\Beta.exe")),
        ("alpha.exe", Some(r"C:\Games\Alpha.exe")),
    ]);
    let mut ids = Vec::new();
    for path in [r"C:\Games\Beta.exe", r"C:\Games\Alpha.exe"] {
        ids.push(set.games.add(path).await.expect("add").id);
    }
    set.games.snapshot().await.expect("snapshot");
    let off = Activity {
        enabled: false,
        game: None,
    };
    set.games.set_sharing(&ids[0], true).await.expect("share");
    assert_eq!(set.games.activity().await, off);
    set.games.set_background(true).await.expect("on");
    set.game_is(Some("Beta")).await;
    let activity = json!(set.games.activity().await);
    assert_eq!(
        activity,
        json!({ "enabled": true, "game": { "id": ids[0], "name": "Beta" } })
    );
    let scans = set.fake.scans();
    // The overlay is another choice and does not hide it.
    set.games.set_overlay(&ids[0], true).await.expect("overlay");
    set.game_is(Some("Beta")).await;
    assert_eq!(set.fake.scans(), scans);

    // Another choice needs another look.
    set.games.set_sharing(&ids[1], true).await.expect("share");
    assert_eq!(set.games.activity().await.game, None);
    look(&set).await;
    let first = ids.iter().min().expect("ids");
    let activity = set.games.activity().await.game.expect("game");
    assert_eq!(activity.id, *first, "always the same of two");
    set.games.set_sharing(first, false).await.expect("private");
    assert_eq!(set.games.activity().await.game, None);
    look(&set).await;
    assert_ne!(set.games.activity().await.game.expect("game").id, *first);
    set.games.set_background(false).await.expect("off");
    assert_eq!(set.games.activity().await, off);
}

/// One background look, without the wait for the next tick.
async fn look(set: &Set) {
    let generation = set.games.state().generation;
    if set.games.look(Some(generation)).await.is_err() {
        set.games.state().cached = None;
    }
}

#[tokio::test]
async fn the_activity_expires_and_a_failed_look_shows_nothing() {
    let set = Set::new();
    set.fake.at("2026-10-24T10:00:00Z");
    set.fake.run(&[("game.exe", Some(GAME))]);
    let id = set.games.add(GAME).await.expect("add").id;
    set.games.set_sharing(&id, true).await.expect("share");
    set.games.set_background(true).await.expect("on");
    set.game_is(Some("game")).await;

    // The last answer holds while the next look is under way.
    set.fake.looks.shut(true);
    let next = tokio::spawn({
        let (games, generation) = (set.games.clone(), set.games.state().generation);
        async move { games.look(Some(generation)).await }
    });
    let scans = set.fake.scans();
    set.until("the look", || {
        set.fake.scans() > scans || set.fake.looks.passed() > 1
    })
    .await;
    set.game_is(Some("game")).await;
    *set.fake.programs.lock().expect("lock") = None;
    set.fake.looks.shut(false);
    let failed = next.await.expect("task").expect("snapshot");
    assert_eq!(failed.detection, "unavailable");
    assert_eq!(set.games.activity().await.game, None);

    set.fake.run(&[("game.exe", Some(GAME))]);
    look(&set).await;
    set.game_is(Some("game")).await;
    set.fake.found(Availability::Missing);
    look(&set).await;
    assert_eq!(set.games.activity().await.game, None);
    set.fake.found(Availability::Available);
    look(&set).await;
    set.fake.at("2026-10-24T10:01:30Z");
    set.game_is(Some("game")).await;
    set.fake.at("2026-10-24T10:01:31Z");
    assert_eq!(set.games.activity().await.game, None);
}

#[tokio::test]
async fn only_the_chosen_adapter_makes_a_game_counter_strike() {
    let set = Set::new();
    set.fake.run(&[("cs2.exe", Some(r"C:\Games\cs2.exe"))]);
    let id = set.games.add(r"C:\Games\cs2.exe").await.expect("add").id;
    set.games.set_sharing(&id, true).await.expect("share");
    set.games.set_background(true).await.expect("on");
    set.game_is(Some("cs2")).await;
    let game = |a: Activity| a.game.expect("game").canonical_game_id;
    assert_eq!(game(set.games.activity().await), None);
    let adapter = JoinAdapter::parse(&json!("cs2-steam")).expect("adapter");
    assert_eq!(set.games.set_join_adapter(&id, adapter).await, Ok(true));
    assert_eq!(set.games.activity().await.game, None);
    look(&set).await;
    assert_eq!(game(set.games.activity().await), Some("steam:730"));
    assert_eq!(set.saved()["games"][0]["joinAdapter"], "cs2-steam");
    let saved = set.reload().snapshot().await.expect("snapshot");
    assert_eq!(saved.games[0].join_adapter, JoinAdapter::Cs2Steam);
    assert_eq!(
        set.games.set_join_adapter("other", adapter).await,
        Ok(false)
    );
    for bad in [
        json!("cs2.exe --join"),
        json!(null),
        json!(["none"]),
        json!({ "none": null }),
    ] {
        assert!(JoinAdapter::parse(&bad).is_err(), "{bad}");
    }
}

#[tokio::test]
async fn names_are_checked_and_kept() {
    for bad in [
        json!(null),
        json!(42),
        json!(""),
        json!("   "),
        json!("x".repeat(81)),
        json!(format!(" {} ", "x".repeat(80))),
        json!("😀".repeat(41)),
        json!("bad\nname"),
        json!(GAME),
        json!("foo/bar"),
    ] {
        assert_eq!(check_name(&bad), Err(BAD_NAME.into()), "{bad}");
    }
    assert_eq!(
        check_name(&json!("  My Game.exe ")),
        Ok("My Game.exe".into())
    );
    assert_eq!(default_name(r"C:\Games\.exe"), "Game");
    assert_eq!(
        units(&default_name(&format!("{}.exe", "😀".repeat(41)))),
        80
    );

    let set = Set::new();
    let id = set.games.add(GAME).await.expect("add").id;
    assert!(is_game_id(&id));
    assert!(!is_game_id("x") && !is_game_id(&"g".repeat(36)));
    assert_eq!(set.games.set_name(&id, "My Game".into()).await, Ok(true));
    assert_eq!(set.games.set_name("absent", "x".into()).await, Ok(false));
    let saved = set.reload().snapshot().await.expect("snapshot");
    assert_eq!(saved.games[0].display_name, "My Game");
}
