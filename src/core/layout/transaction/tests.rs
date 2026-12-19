//! Reflow regressions with real Smithay configure and acknowledgement state.

use std::io::Write;
use std::os::unix::net::UnixStream;

use super::*;
use crate::core::layout::*;
use crate::core::test_support::{headless, mapped_window};
use smithay::reexports::wayland_server::Display;

fn acknowledge(display: &mut Display<State>, state: &mut State, peer: &mut UnixStream, id: u64) {
    let managed = &state.core.layout.windows[&id];
    let serial = managed.pending.as_ref().unwrap().serial;
    let root = managed.root.clone();
    let words = [3, (12 << 16) | 4, u32::from(serial)]; // xdg_surface.ack_configure
    peer.write_all(
        &words
            .into_iter()
            .flat_map(u32::to_ne_bytes)
            .collect::<Vec<_>>(),
    )
    .unwrap();
    display.dispatch_clients(state).unwrap();
    // Exercise the real pre-commit hook without attaching a test SHM buffer.
    on_pre_commit(state, &root);
    assert!(state.core.layout.windows[&id].pending.is_none());
}

fn two_windows(display: &mut Display<State>, state: &mut State) -> ([UnixStream; 2], [u64; 2]) {
    let (first, window) = mapped_window(display, state);
    let first_id = state.core.layout.by_window(&window).unwrap().id;
    let (second, window) = mapped_window(display, state);
    let second_id = state.core.layout.by_window(&window).unwrap().id;
    LayoutManager::relayout(state);
    return ([first, second], [first_id, second_id]);
}

#[test]
fn unchanged_relayout_keeps_serials_and_waits_for_every_client() {
    let (_event_loop, mut display, mut state) = headless();
    let (mut peers, ids) = two_windows(&mut display, &mut state);
    let watcher = state.core.layout.pending_watcher_for(ids[0]).unwrap();
    let targets = state.core.layout.pending_targets();
    let serials = ids.map(|id| {
        return state.core.layout.windows[&id]
            .pending
            .as_ref()
            .unwrap()
            .serial;
    });
    let before = ids.map(|id| return state.core.layout.windows[&id].target_rect);
    for _ in 0..3 {
        LayoutManager::relayout(&mut state);
        assert!(!watcher.is_completed());
        assert!(state.core.layout.released.is_empty());
        assert_eq!(
            ids.map(|id| return state.core.layout.windows[&id].target_rect),
            before
        );
        assert_eq!(
            ids.map(|id| return state.core.layout.windows[&id]
                .pending
                .as_ref()
                .unwrap()
                .serial),
            serials
        );
    }
    acknowledge(&mut display, &mut state, &mut peers[0], ids[0]);
    LayoutManager::tick(&mut state);
    assert!(!watcher.is_completed());
    acknowledge(&mut display, &mut state, &mut peers[1], ids[1]);
    LayoutManager::tick(&mut state);
    assert!(watcher.is_completed());
    assert!(state.core.layout.pending.is_empty());
    for id in ids {
        assert_eq!(state.core.layout.windows[&id].target_rect, targets[&id]);
    }
}

#[test]
fn acknowledged_peers_stay_blocked_when_only_positions_change() {
    let (_event_loop, mut display, mut state) = headless();
    let (mut peers, ids) = two_windows(&mut display, &mut state);
    let blocker = state.core.layout.windows[&ids[0]]
        .pending
        .as_ref()
        .unwrap()
        .transaction
        .blocker();
    acknowledge(&mut display, &mut state, &mut peers[0], ids[0]);
    let serial = state.core.layout.windows[&ids[1]]
        .pending
        .as_ref()
        .unwrap()
        .serial;
    let mut targets = state.core.layout.pending_targets();
    for rect in targets.values_mut() {
        rect.loc.x += 7;
    }
    apply_desired(&mut state, targets.clone(), Instant::now());
    assert_eq!(blocker.state(), BlockerState::Pending);
    assert_eq!(
        state.core.layout.windows[&ids[1]]
            .pending
            .as_ref()
            .unwrap()
            .serial,
        serial
    );
    assert_eq!(state.core.layout.pending_targets(), targets);
    acknowledge(&mut display, &mut state, &mut peers[1], ids[1]);
    LayoutManager::tick(&mut state);
    assert_eq!(blocker.state(), BlockerState::Released);
    for id in ids {
        assert_eq!(state.core.layout.windows[&id].target_rect, targets[&id]);
    }
}

#[test]
fn a_new_configure_does_not_discard_an_unanswered_peer() {
    let (_event_loop, mut display, mut state) = headless();
    let (mut peers, ids) = two_windows(&mut display, &mut state);
    let blocker = state.core.layout.windows[&ids[0]]
        .pending
        .as_ref()
        .unwrap()
        .transaction
        .blocker();
    let watcher = state.core.layout.pending_watcher_for(ids[0]).unwrap();
    acknowledge(&mut display, &mut state, &mut peers[0], ids[0]);
    let serial = state.core.layout.windows[&ids[1]]
        .pending
        .as_ref()
        .unwrap()
        .serial;
    let mut targets = state.core.layout.pending_targets();
    targets.get_mut(&ids[0]).unwrap().size.w += 13;
    apply_desired(&mut state, targets, Instant::now());
    assert!(!watcher.is_completed());
    assert_eq!(blocker.state(), BlockerState::Pending);
    assert_eq!(
        state.core.layout.windows[&ids[1]]
            .pending
            .as_ref()
            .unwrap()
            .serial,
        serial
    );
    acknowledge(&mut display, &mut state, &mut peers[0], ids[0]);
    LayoutManager::tick(&mut state);
    assert!(!state.core.layout.pending.is_empty());
    assert_eq!(blocker.state(), BlockerState::Pending);
    acknowledge(&mut display, &mut state, &mut peers[1], ids[1]);
    LayoutManager::tick(&mut state);
    assert_eq!(blocker.state(), BlockerState::Released);
    assert!(state.core.layout.pending.is_empty());
}

#[test]
fn only_an_unfinished_transaction_can_be_joined() {
    let transaction = Transaction::new();
    let watcher = transaction.watcher();
    let participant = watcher.join().unwrap();
    assert!(Arc::ptr_eq(&transaction.inner, &participant.inner));
    transaction.inner.completed.store(true, Ordering::Relaxed);
    assert!(watcher.join().is_none());
    drop(participant);
    drop(transaction);
    assert!(watcher.join().is_none());
}

#[test]
fn an_expired_transaction_releases_on_the_next_relayout() {
    let (_event_loop, mut display, mut state) = headless();
    let (_peers, ids) = two_windows(&mut display, &mut state);
    let transaction = &state.core.layout.windows[&ids[0]]
        .pending
        .as_ref()
        .unwrap()
        .transaction;
    // Simulate the deadline callback without waiting on a wall-clock timeout.
    transaction.inner.completed.store(true, Ordering::Relaxed);
    LayoutManager::relayout(&mut state);
    LayoutManager::tick(&mut state);
    assert!(state.core.layout.pending.is_empty());
    assert!(state.core.layout.released.is_empty());
    for id in ids {
        assert!(state.core.layout.windows[&id].pending.is_none());
    }
}

#[test]
fn minimizing_an_unanswered_peer_removes_it_from_the_transaction() {
    let (_event_loop, mut display, mut state) = headless();
    let (mut peers, ids) = two_windows(&mut display, &mut state);
    let blocker = state.core.layout.windows[&ids[0]]
        .pending
        .as_ref()
        .unwrap()
        .transaction
        .blocker();
    acknowledge(&mut display, &mut state, &mut peers[0], ids[0]);
    assert!(LayoutManager::minimize_window(&mut state, ids[1]));
    assert!(state.core.layout.windows[&ids[1]].pending.is_none());
    assert_eq!(blocker.state(), BlockerState::Pending);
    acknowledge(&mut display, &mut state, &mut peers[0], ids[0]);
    LayoutManager::tick(&mut state);
    assert_eq!(blocker.state(), BlockerState::Released);
    assert!(state.core.layout.pending.is_empty());
}

#[test]
fn starting_a_drag_releases_its_old_configure_participation() {
    let (_event_loop, mut display, mut state) = headless();
    let (mut peers, ids) = two_windows(&mut display, &mut state);
    let blocker = state.core.layout.windows[&ids[0]]
        .pending
        .as_ref()
        .unwrap()
        .transaction
        .blocker();
    acknowledge(&mut display, &mut state, &mut peers[0], ids[0]);
    let managed = state.core.layout.windows.get_mut(&ids[1]).unwrap();
    managed.drag_rect = Some(managed.target_rect);
    LayoutManager::relayout(&mut state);
    LayoutManager::tick(&mut state);
    assert!(state.core.layout.windows[&ids[1]].pending.is_none());
    assert_eq!(blocker.state(), BlockerState::Released);
    assert!(state.core.layout.pending.is_empty());
}

#[test]
fn scoped_reflow_preserves_unaffected_targets_after_the_old_cohort_expires() {
    let (_event_loop, mut display, mut state) = headless();
    let (_peers, ids) = two_windows(&mut display, &mut state);
    let old_target = state.core.layout.pending_target(ids[1]).unwrap();
    let transaction = &state.core.layout.windows[&ids[1]]
        .pending
        .as_ref()
        .unwrap()
        .transaction;
    transaction.inner.completed.store(true, Ordering::Relaxed);
    let desired = HashMap::from([(ids[0], state.core.layout.windows[&ids[0]].target_rect)]);
    apply_desired_scoped(
        &mut state,
        desired,
        &HashSet::from([ids[0]]),
        Some(Instant::now()),
    );
    let retained = state
        .core
        .layout
        .pending_target(ids[1])
        .unwrap_or(state.core.layout.windows[&ids[1]].target_rect);
    assert_eq!(retained, old_target);
    assert_eq!(state.core.layout.released.len(), 1);
    notify_released_transactions(&mut state);
    assert!(state.core.layout.released.is_empty());
}

fn second_output(state: &mut State) -> smithay::output::Output {
    use smithay::output::{Mode, Output, PhysicalProperties, Subpixel};
    let output = Output::new(
        "second".to_owned(),
        PhysicalProperties {
            size: (0, 0).into(),
            subpixel: Subpixel::Unknown,
            make: "Poly".to_owned(),
            model: "Test".to_owned(),
            serial_number: "Test".to_owned(),
        },
    );
    output.change_current_state(
        Some(Mode {
            size: (1280, 720).into(),
            refresh: 60_000,
        }),
        Some(smithay::utils::Transform::Normal),
        None,
        Some((1920, 0).into()),
    );
    state.core.space.map_output(&output, (1920, 0));
    state.core.layout.ensure_output(&output);
    return output;
}

#[test]
fn per_output_transactions_do_not_block_each_other() {
    let (_event_loop, mut display, mut state) = headless();
    let (mut peers, ids) = two_windows(&mut display, &mut state);
    let first = state.core.space.outputs().next().unwrap().clone();
    let second = second_output(&mut state);
    let window = state.core.layout.windows[&ids[1]].window.clone();
    assert!(LayoutManager::assign_output(
        &mut state,
        &window,
        second.clone()
    ));
    LayoutManager::relayout_dirty(&mut state);

    // One pending cohort per output instead of a single global transaction.
    assert!(
        state
            .core
            .layout
            .pending_watcher_for_output(&first)
            .is_some()
    );
    assert!(
        state
            .core
            .layout
            .pending_watcher_for_output(&second)
            .is_some()
    );
    let first_watcher = state
        .core
        .layout
        .pending_watcher_for_output(&first)
        .unwrap();
    let second_watcher = state
        .core
        .layout
        .pending_watcher_for_output(&second)
        .unwrap();
    assert!(
        !first_watcher.is_completed(),
        "the first output waits for its own client"
    );
    assert!(
        !second_watcher.is_completed(),
        "the second output waits for its own client"
    );

    // The client on the first output acknowledges: its reflow applies even
    // though the second output's client has not answered yet.
    let target = state.core.layout.pending_target(ids[0]).unwrap();
    let second_serial = state.core.layout.windows[&ids[1]]
        .pending
        .as_ref()
        .unwrap()
        .serial;
    acknowledge(&mut display, &mut state, &mut peers[0], ids[0]);
    LayoutManager::tick(&mut state);
    assert!(first_watcher.is_completed());
    assert!(!second_watcher.is_completed());
    assert_eq!(state.core.layout.windows[&ids[0]].target_rect, target);
    assert_eq!(
        state.core.layout.windows[&ids[1]]
            .pending
            .as_ref()
            .unwrap()
            .serial,
        second_serial,
        "the other output's transaction was not disturbed"
    );
    assert!(
        state
            .core
            .layout
            .pending_watcher_for_output(&first)
            .is_none()
    );
    assert!(
        state
            .core
            .layout
            .pending_watcher_for_output(&second)
            .is_some()
    );

    // The second output's client still holds its own cohort.
    acknowledge(&mut display, &mut state, &mut peers[1], ids[1]);
    LayoutManager::tick(&mut state);
    assert!(second_watcher.is_completed());
    assert!(state.core.layout.pending.is_empty());
}
