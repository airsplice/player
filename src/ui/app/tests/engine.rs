//! What the show does with the engine playing each file, with fakes for
//! engines (`media::engine::fake`): no window, no file and no decoder,
//! and time passes for a film only when the test moves it on.

use super::*;
use crate::media::engine::fake::{Film, Studio};

/// A show with no window whose files are the studio's.
fn show_of(studio: &Studio, files: Vec<PathBuf>, cx: &mut gpui::TestAppContext) -> gpui::Entity<Show> {
    let opener = studio.opener();
    let show = cx.new(|cx| {
        let mut show = Show::new(Vec::new(), None, Show::TEST_STAGE.largest, opener, false, cx);
        // Put in as they are: adding them would look for them on the disk.
        show.playlist.entries = files;
        show.play_index(0, cx);
        show
    });
    cx.run_until_parked();
    show
}

#[gpui::test]
fn a_clip_that_ends_is_followed_as_repeat_and_autoplay_say(cx: &mut gpui::TestAppContext) {
    let studio = Studio::default();
    let files = vec![studio.film("a.mp4", Film::video(2.0)), studio.film("b.mp4", Film::video(2.0))];
    let show = show_of(&studio, files, cx);
    let a = studio.last("a.mp4").expect("the first entry opened");
    assert!(!a.is_paused(), "and playing");
    assert_eq!(show.read_with(cx, |v, _| v.tabs.current), Some(0));

    // It ends: the next entry plays, and the first is closed.
    a.advance(2.0);
    show_until(&show, cx, "the playlist to move on", |v| v.tabs.current == Some(1) && v.shown.player.is_some());
    let b = studio.last("b.mp4").unwrap();
    assert!(!b.is_paused() && !a.is_open());

    // Repeat one: the entry starts again.
    show.update(cx, |v, _| v.repeat = Repeat::One);
    let seeks = b.seeks();
    b.advance(2.0);
    show_until(&show, cx, "the entry to start again", |_| b.seeks() > seeks);
    assert_eq!((b.position(), b.is_paused(), show.read_with(cx, |v, _| v.tabs.current)), (0.0, false, Some(1)));

    // Autoplay off: held at its end.
    show.update(cx, |v, _| (v.repeat, v.autoplay) = (Repeat::Off, false));
    b.advance(2.0);
    show_until(&show, cx, "the entry to be held at its end", |v| v.shown.ended);
    assert!(b.is_paused() && b.is_open());

    // The last entry with repeat all: round to the first.
    show.update(cx, |v, cx| {
        (v.repeat, v.autoplay) = (Repeat::All, true);
        v.play_index(1, cx);
    });
    cx.run_until_parked();
    let b = studio.last("b.mp4").unwrap();
    b.advance(2.0);
    show_until(&show, cx, "the playlist to come round", |v| v.tabs.current == Some(0) && v.shown.player.is_some());
    assert!(!studio.last("a.mp4").unwrap().is_paused());
}

#[gpui::test]
fn commands_reach_the_engine_on_screen(cx: &mut gpui::TestAppContext) {
    let studio = Studio::default();
    let files = vec![studio.film("a.mp4", Film::video(60.0)), studio.film("song.mp3", Film::music(60.0))];
    let show = show_of(&studio, files, cx);
    let a = studio.last("a.mp4").unwrap();

    show.update(cx, |v, cx| v.play_pause(cx));
    assert!(a.is_paused());
    show.update(cx, |v, cx| v.play_pause(cx));
    assert!(!a.is_paused());

    a.advance(20.0);
    show.update(cx, |v, cx| v.seek_to(30.0, cx));
    assert_eq!((a.position(), a.seeks()), (30.0, 1));
    show.update(cx, |v, cx| v.seek_backward(cx));
    assert!(a.position() < 30.0 && a.seeks() == 2, "at {}", a.position());

    show.update(cx, |v, cx| {
        v.set_volume(0.25, cx);
        v.toggle_mute(cx);
    });
    assert_eq!(a.volume(), (0.25, true));

    // The size the picture is shown at, and the upscaling setting.
    show.update(cx, |v, cx| {
        v.advance(Stage { largest: (640, 360), ..Show::TEST_STAGE }, cx);
        v.set_upscaling(!v.upscaling, cx);
    });
    assert_eq!((a.limit(), a.upscaling()), ((640, 360), show.read_with(cx, |v, _| v.upscaling)));

    // A remote's Play of the other entry: opened with the volume as it
    // is, and the first let go.
    show.update(cx, |v, cx| v.remote_command(crate::remote::Command::Play(2), cx));
    cx.run_until_parked();
    let song = studio.last("song.mp3").expect("the entry a remote asked for");
    assert_eq!((song.volume(), song.is_paused(), a.is_open()), ((0.25, true), false, false));
    assert_eq!(show.read_with(cx, |v, _| v.title()), "song - Airsplice Player");

    show.update(cx, |v, cx| v.stop(cx));
    assert!(!song.is_open() && show.read_with(cx, |v, _| v.shown.player.is_none()));
}

#[gpui::test]
fn an_engine_that_fails_or_loses_its_sound_is_said(cx: &mut gpui::TestAppContext) {
    let studio = Studio::default();
    let files = vec![studio.film("a.mp4", Film::video(60.0)), studio.film("b.mp4", Film::video(60.0)), PathBuf::from("/fake/missing.mp4")];
    let show = show_of(&studio, files, cx);
    let a = studio.last("a.mp4").unwrap();

    a.lose_sound(true);
    show_until(&show, cx, "the lost sound to be said", |v| v.problems().is_some_and(|p| p.contains("Sound output lost")));
    a.lose_sound(false);
    show_until(&show, cx, "the sound to be back", |v| v.problems().is_none());

    // It breaks off: held with its error, and the next entry not played.
    a.fail("the disk went away");
    show_until(&show, cx, "the failure to be noticed", |v| v.shown.ended);
    show.read_with(cx, |v, _| {
        assert_eq!(v.shown.error.as_deref(), Some("the disk went away"));
        assert_eq!(v.tabs.current, Some(0));
    });
    assert!(a.is_paused() && studio.last("b.mp4").is_none_or(|b| b.is_paused()), "nothing else started");

    // A file that cannot be opened: its error is on screen, and the show
    // goes on taking commands.
    show.update(cx, |v, cx| v.play_index(2, cx));
    cx.run_until_parked();
    show.read_with(cx, |v, _| {
        assert!(v.shown.player.is_none() && v.shown.error.as_deref().is_some_and(|e| e.contains("no such file")), "{:?}", v.shown.error);
    });
    show.update(cx, |v, cx| v.play_index(1, cx));
    cx.run_until_parked();
    assert!(studio.last("b.mp4").is_some_and(|b| b.is_open() && !b.is_paused()));
}

#[gpui::test]
fn a_tab_opened_in_the_background_is_cued_and_waits_its_turn(cx: &mut gpui::TestAppContext) {
    let studio = Studio::default();
    let files = vec![studio.film("a.mp4", Film::video(60.0)), studio.film("slide.png", Film::still())];
    let show = show_of(&studio, files, cx);
    show.update(cx, |v, cx| v.set_volume(0.5, cx));
    let a = studio.last("a.mp4").unwrap();

    show.update(cx, |v, cx| v.open_in_new_tab(1, cx));
    cx.run_until_parked();
    let slide = studio.last("slide.png").expect("the tab's file opened");
    // Opened once, at the size the picture is shown at and the volume as
    // it is, and held in the background while the first plays on.
    assert_eq!(studio.opened().iter().filter(|(p, _)| p.ends_with("slide.png")).count(), 1);
    assert_eq!((slide.options.limit, slide.options.volume), (Some(Show::TEST_STAGE.largest), 0.5));
    assert!(slide.is_background() && slide.is_paused() && !a.is_paused() && !a.is_background());
    assert_eq!(show.read_with(cx, |v, _| (v.tabs.open.len(), v.tabs.active)), (2, Some(0)));

    // Cut to it: the two change places.
    show.update(cx, |v, cx| v.activate_tab(1, cx));
    assert!(a.is_background() && a.is_paused() && a.is_open(), "the first is parked, not closed");
    assert!(!slide.is_background() && !slide.is_paused());
    assert!(show.read_with(cx, |v, _| v.shown.player.as_ref().is_some_and(|p| p.is_still())));
}
