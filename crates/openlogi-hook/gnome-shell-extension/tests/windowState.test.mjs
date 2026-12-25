import assert from 'node:assert/strict';
import test from 'node:test';

import {
    MAIN_APP_ID,
    MAIN_WINDOW_TITLE,
    SavePhase,
    WindowPhase,
    WindowStateTracker,
    attachAttentionFilter,
    createAwaitingMapState,
    createUnloadedSaveState,
    detachAttentionFilter,
    isMainOwned,
    isMainWindow,
    isVisible,
    mayBecomeMainWindow,
    parseState,
    savedMainFrame,
    serializeState,
    shouldSuppressAttention,
    transitionSavePhase,
    transitionWindowPhase,
} from '../openlogi-frontmost@openlogi.dev/windowStatePolicy.js';

function makeWindow({
    wmClass = MAIN_APP_ID,
    title = MAIN_WINDOW_TITLE,
    mapped = true,
    frame = {x: 100, y: 100, width: 1280, height: 820},
    maximized = 0,
    actor = {opacity: 255},
    forbidTitleRead = false,
} = {}) {
    let nextId = 1;
    const listeners = new Map();
    const moves = [];
    const win = {
        mapped,
        maximized_horizontally: false,
        maximized_vertically: false,
        moves,
        listeners,
        get_wm_class: () => wmClass,
        get_title() {
            if (forbidTitleRead)
                throw new Error('get_title must not be called for unrelated windows');
            return title;
        },
        get_compositor_private: () => actor,
        get_frame_rect: () => ({...frame}),
        get_maximized: () => maximized,
        move_resize_frame(_userOp, x, y, width, height) {
            moves.push({x, y, width, height});
            frame = {x, y, width, height};
        },
        setFrame(next) {
            frame = {...next};
        },
        connect(signal, cb) {
            const id = nextId++;
            listeners.set(id, {signal, cb});
            return id;
        },
        disconnect(id) {
            listeners.delete(id);
        },
        emit(signal) {
            for (const {signal: s, cb} of [...listeners.values()]) {
                if (s === signal)
                    cb(win);
            }
        },
    };
    return win;
}

function makeHarness(initialWindows = [], savedJson = null, {writeOk = true} = {}) {
    let nextTimer = 1;
    const timers = new Map();
    const cancelled = [];
    const writes = [];
    const logs = [];
    const displayListeners = new Map();
    let nextDisplayId = 1;
    let shouldWriteSucceed = writeOk;

    const display = {
        list_all_windows: () => [...initialWindows],
        connect(signal, cb) {
            const id = nextDisplayId++;
            displayListeners.set(id, {signal, cb});
            return id;
        },
        disconnect(id) {
            displayListeners.delete(id);
        },
        emit(signal, window) {
            for (const {signal: s, cb} of [...displayListeners.values()]) {
                if (s === signal)
                    cb(display, window);
            }
        },
    };

    const tracker = new WindowStateTracker({
        readState: () => savedJson,
        writeState: text => {
            if (!shouldWriteSucceed)
                return false;
            writes.push(text);
            savedJson = text;
            return true;
        },
        scheduleTimeout(delayMs, callback) {
            const id = nextTimer++;
            timers.set(id, {delayMs, callback});
            return id;
        },
        cancelTimeout(id) {
            cancelled.push(id);
            timers.delete(id);
        },
        log: message => logs.push(message),
    });

    function runTimers(delayMs) {
        for (const [id, entry] of [...timers.entries()]) {
            if (entry.delayMs === delayMs) {
                const keep = entry.callback();
                if (!keep)
                    timers.delete(id);
            }
        }
    }

    return {
        tracker,
        display,
        timers,
        cancelled,
        writes,
        logs,
        runTimers,
        setWriteResult(next) {
            shouldWriteSucceed = next;
        },
    };
}

test('only OpenLogi main windows match, and unrelated windows never read get_title', () => {
    const main = makeWindow();
    const settings = makeWindow({title: 'Settings'});
    const ring = makeWindow({wmClass: 'openlogi-action-ring', title: 'OpenLogi'});
    const unrelated = makeWindow({wmClass: 'org.gnome.TextEditor', forbidTitleRead: true});

    assert.equal(isMainWindow(main), true);
    assert.equal(isMainWindow(settings), false);
    assert.equal(isMainWindow(ring), false);
    assert.equal(isMainWindow(unrelated), false);
    assert.equal(mayBecomeMainWindow(unrelated), false);
    assert.equal(mayBecomeMainWindow(makeWindow({wmClass: null, forbidTitleRead: true})), true);
    assert.equal(mayBecomeMainWindow(settings), false);
});

test('state parsing keeps a whole rectangle and drops half-invalid entries', () => {
    assert.deepEqual(
        parseState(JSON.stringify({
            main: {x: 10, y: 20, width: 1280, height: 820},
        })),
        {main: {x: 10, y: 20, width: 1280, height: 820}});
    assert.deepEqual(
        parseState(JSON.stringify({main: {x: 1, y: 2, width: 0, height: 3}})),
        null);
    assert.equal(parseState(JSON.stringify({flow: {x: -4, y: 5.5}})), null);
    assert.equal(parseState('not json'), null);
    assert.equal(parseState(''), null);
});

test('serialized state round-trips', () => {
    const state = {main: {x: 10, y: 20, width: 1280, height: 820}};
    assert.deepEqual(parseState(serializeState(state)), state);
    assert.ok(serializeState(state).endsWith('\n'));
});

test('transient surfaces never raise attention notifications', () => {
    for (const appId of [
        'openlogi-lock-key-osd',
        'openlogi-notice',
        'openlogi-action-ring',
    ])
        assert.equal(shouldSuppressAttention(appId), true, appId);

    for (const appId of ['org.openlogi.openlogi', 'org.gnome.TextEditor', null, ''])
        assert.equal(shouldSuppressAttention(appId), false, String(appId));
});

test('attention filter swaps Main.windowAttentionHandler listeners cleanly and restores them', () => {
    const connections = new Map();
    const display = {
        connectObject(...args) {
            const owner = args[args.length - 1];
            const map = new Map();
            for (let i = 0; i < args.length - 1; i += 2)
                map.set(args[i], args[i + 1]);
            connections.set(owner, map);
        },
        disconnectObject(owner) {
            connections.delete(owner);
        },
        emit(signal, window) {
            for (const map of connections.values()) {
                const fn = map.get(signal);
                if (fn)
                    fn(display, window);
            }
        },
    };

    const forwarded = [];
    const handler = {
        _onWindowDemandsAttention(d, window) {
            assert.equal(this, handler);
            forwarded.push({display: d, wmClass: window.get_wm_class()});
        },
    };
    const bound = handler._onWindowDemandsAttention.bind(handler);
    display.connectObject(
        'window-demands-attention', bound,
        'window-marked-urgent', bound,
        handler);

    const token = {};
    assert.equal(attachAttentionFilter(display, handler, token), true);
    assert.equal(connections.has(handler), false);
    assert.equal(connections.has(token), true);

    const win = appId => ({get_wm_class: () => appId});
    display.emit('window-demands-attention', win('openlogi-lock-key-osd'));
    display.emit('window-marked-urgent', win('openlogi-notice'));
    display.emit('window-demands-attention', win('openlogi-action-ring'));
    assert.deepEqual(forwarded, []);

    display.emit('window-demands-attention', win('org.gnome.TextEditor'));
    display.emit('window-marked-urgent', win('org.openlogi.openlogi'));
    assert.deepEqual(forwarded, [
        {display, wmClass: 'org.gnome.TextEditor'},
        {display, wmClass: 'org.openlogi.openlogi'},
    ]);

    detachAttentionFilter(display, handler, token);
    assert.equal(connections.has(token), false);
    assert.equal(connections.has(handler), true);

    display.emit('window-demands-attention', win('openlogi-notice'));
    assert.deepEqual(forwarded, [
        {display, wmClass: 'org.gnome.TextEditor'},
        {display, wmClass: 'org.openlogi.openlogi'},
        {display, wmClass: 'openlogi-notice'},
    ]);
});

test('lifecycle state machine enforces valid transitions and refuses every illegal one', () => {
    const actor = {opacity: 200};
    const win = makeWindow({actor});
    const cleared = [];
    const hooks = {
        clearTimer: id => cleared.push(id),
        moveResize: () => {},
        scheduleReveal: () => 99,
    };

    const awaiting = createAwaitingMapState(win, actor, 200);
    assert.equal(isMainOwned(awaiting), true);
    assert.equal(isVisible(awaiting), false);

    // Illegal reveal before restore.
    const revealBeforeRestore = transitionWindowPhase(awaiting, {type: 'reveal'}, hooks);
    assert.equal(revealBeforeRestore.accepted, false);
    assert.equal(revealBeforeRestore.state.phase, WindowPhase.AWAITING_MAP);

    // Valid restore -> HiddenRestoring.
    actor.opacity = 0;
    const restoring = transitionWindowPhase(awaiting, {
        type: 'restore',
        target: {x: 10, y: 20, width: 1000, height: 700},
        windowMapped: true,
    }, hooks);
    assert.equal(restoring.accepted, true);
    assert.equal(restoring.state.phase, WindowPhase.HIDDEN_RESTORING);

    // Illegal duplicate restore while HiddenRestoring.
    const doubleRestore = transitionWindowPhase(restoring.state, {
        type: 'restore',
        target: {x: 10, y: 20, width: 1000, height: 700},
        windowMapped: true,
    }, hooks);
    assert.equal(doubleRestore.accepted, false);

    // Valid reveal -> Visible, restoring opacity.
    const visible = transitionWindowPhase(restoring.state, {type: 'reveal'}, hooks);
    assert.equal(visible.accepted, true);
    assert.equal(visible.state.phase, WindowPhase.VISIBLE);
    assert.equal(isVisible(visible.state), true);
    assert.equal(actor.opacity, 200);
    assert.deepEqual(cleared, [99]);

    // Illegal restore and reveal while Visible.
    assert.equal(
        transitionWindowPhase(visible.state, {type: 'restore', target: null}, hooks).accepted,
        false);
    assert.equal(transitionWindowPhase(visible.state, {type: 'reveal'}, hooks).accepted, false);

    // Valid stop -> Stopped.
    const stopped = transitionWindowPhase(visible.state, {type: 'stop'}, hooks);
    assert.equal(stopped.accepted, true);
    assert.equal(stopped.state.phase, WindowPhase.STOPPED);
    assert.equal(isMainOwned(stopped.state), false);

    // Every transition after Stopped is refused (restore-after-stop, reveal-after-stop, stop-after-stop).
    assert.equal(
        transitionWindowPhase(stopped.state, {
            type: 'restore',
            target: {x: 10, y: 20, width: 1000, height: 700},
            windowMapped: true,
        }, hooks).accepted,
        false);
    assert.equal(transitionWindowPhase(stopped.state, {type: 'reveal'}, hooks).accepted, false);
    assert.equal(transitionWindowPhase(stopped.state, {type: 'stop'}, hooks).accepted, false);
});

test('disabling before map or before reveal cancels timers and restores actor opacity', () => {
    const saved = serializeState({main: {x: 40, y: 50, width: 1100, height: 740}});

    // Disable before map (AwaitingMap with actor hidden at opacity 0).
    const actorBeforeMap = {opacity: 210};
    const unmappedMain = makeWindow({mapped: false, actor: actorBeforeMap});
    const beforeMap = makeHarness([unmappedMain], saved);
    beforeMap.tracker.enable(beforeMap.display);
    assert.equal(beforeMap.tracker.phase, WindowPhase.AWAITING_MAP);
    assert.equal(actorBeforeMap.opacity, 0);
    beforeMap.tracker.disable();
    assert.equal(actorBeforeMap.opacity, 210);
    assert.equal(beforeMap.timers.size, 0);
    assert.equal(unmappedMain.listeners.size, 0);

    // Disable before the 80 ms reveal fires (HiddenRestoring).
    const actorBeforeReveal = {opacity: 240};
    const mappedMain = makeWindow({mapped: true, actor: actorBeforeReveal});
    const beforeReveal = makeHarness([mappedMain], saved);
    beforeReveal.tracker.enable(beforeReveal.display);
    assert.equal(beforeReveal.tracker.phase, WindowPhase.HIDDEN_RESTORING);
    assert.equal(actorBeforeReveal.opacity, 0);
    assert.equal(mappedMain.moves.length, 1);
    beforeReveal.tracker.disable();
    assert.equal(actorBeforeReveal.opacity, 240);
    assert.equal(beforeReveal.timers.size, 0);
    assert.equal(mappedMain.listeners.size, 0);
});

test('unrelated windows never read or log titles and auxiliary OpenLogi windows are ignored', () => {
    const saved = serializeState({main: {x: 80, y: 90, width: 1200, height: 760}});
    const secretDoc = makeWindow({
        wmClass: 'org.gnome.TextEditor',
        title: 'TOP_SECRET_CONTRACT.pdf',
        forbidTitleRead: true,
    });
    const settingsDialog = makeWindow({
        wmClass: MAIN_APP_ID,
        title: 'Settings',
        frame: {x: 300, y: 300, width: 920, height: 640},
    });
    const harness = makeHarness([secretDoc, settingsDialog], saved);

    harness.tracker.enable(harness.display);
    assert.equal(harness.tracker.phase, null);
    assert.equal(settingsDialog.moves.length, 0);
    assert.equal(settingsDialog.listeners.size, 0);
    assert.equal(secretDoc.listeners.size, 0);
    assert.deepEqual(harness.writes, []);
    for (const line of harness.logs) {
        assert.equal(line.includes('TOP_SECRET_CONTRACT'), false);
        assert.equal(line.includes('Settings'), false);
    }

    // Even if Settings closes, saved main placement stays untouched.
    settingsDialog.emit('unmanaged');
    harness.tracker.disable();
    assert.deepEqual(harness.writes, []);
});

test('main window restores saved frame, reveals, skips maximized frames, and persists normal moves', () => {
    const saved = serializeState({main: {x: 80, y: 90, width: 1200, height: 760}});
    const actor = {opacity: 255};
    const main = makeWindow({mapped: true, actor});
    const harness = makeHarness([main], saved);

    harness.tracker.enable(harness.display);
    assert.equal(harness.tracker.phase, WindowPhase.HIDDEN_RESTORING);
    assert.deepEqual(main.moves, [{x: 80, y: 90, width: 1200, height: 760}]);
    assert.equal(actor.opacity, 0);

    // Reveal timer makes it Visible and restores opacity.
    harness.runTimers(80);
    assert.equal(harness.tracker.phase, WindowPhase.VISIBLE);
    assert.equal(actor.opacity, 255);

    // Maximized frame is ignored.
    const maxWin = makeWindow({
        mapped: true,
        actor,
        maximized: 1,
        frame: {x: 0, y: 0, width: 1920, height: 1080},
    });
    main.get_maximized = maxWin.get_maximized;
    main.setFrame({x: 0, y: 0, width: 1920, height: 1080});
    main.emit('size-changed');
    harness.runTimers(300);
    assert.deepEqual(harness.writes, []);

    // Normal move persists.
    main.get_maximized = () => 0;
    main.setFrame({x: 150, y: 160, width: 1180, height: 740});
    main.emit('position-changed');
    harness.runTimers(300);
    assert.equal(harness.writes.length, 1);
    assert.deepEqual(parseState(harness.writes[0]), {
        main: {x: 150, y: 160, width: 1180, height: 740},
    });
    harness.tracker.disable();
});

test('save state machine enforces valid transitions and refuses every illegal one', () => {
    let nextTimer = 1;
    let scheduled = 0;
    let writeResult = true;
    const cancelled = [];
    const writes = [];
    const hooks = {
        scheduleSave: () => {
            scheduled++;
            return nextTimer++;
        },
        cancelTimer: id => cancelled.push(id),
        writeState: text => {
            writes.push(text);
            return writeResult;
        },
    };

    const r1 = {x: 10, y: 20, width: 1100, height: 700};
    const r2 = {x: 30, y: 40, width: 1120, height: 720};

    // Unloaded refuses every transition except load.
    const unloaded = createUnloadedSaveState();
    assert.equal(unloaded.phase, SavePhase.UNLOADED);
    assert.equal(savedMainFrame(unloaded), null);
    assert.equal(transitionSavePhase(unloaded, {type: 'schedule', main: r1}, hooks).accepted, false);
    assert.equal(transitionSavePhase(unloaded, {type: 'flush', main: r1}, hooks).accepted, false);
    assert.equal(transitionSavePhase(unloaded, {type: 'flush'}, hooks).accepted, false);
    assert.equal(transitionSavePhase(unloaded, {type: 'timerFired', timer: 1}, hooks).accepted, false);
    assert.equal(transitionSavePhase(unloaded, {type: 'unload'}, hooks).accepted, false);
    assert.equal(scheduled, 0);
    assert.equal(writes.length, 0);

    // Unloaded -> load -> Clean.
    const cleanRes = transitionSavePhase(unloaded, {type: 'load', state: null}, hooks);
    assert.equal(cleanRes.accepted, true);
    assert.equal(cleanRes.state.phase, SavePhase.CLEAN);
    assert.equal(savedMainFrame(cleanRes.state), null);
    assert.equal(transitionSavePhase(cleanRes.state, {type: 'load', state: {main: r1}}, hooks).accepted, false);
    assert.equal(transitionSavePhase(cleanRes.state, {type: 'timerFired', timer: 1}, hooks).accepted, false);
    assert.equal(transitionSavePhase(cleanRes.state, {type: 'flush'}, hooks).accepted, false);
    assert.equal(
        transitionSavePhase(cleanRes.state, {type: 'schedule', main: {x: 0, y: 0, width: 0, height: 10}}, hooks).accepted,
        false);

    // Clean -> schedule(r1) -> SaveScheduled; duplicate schedule(r1) refused; schedule(r2) reuses timer.
    const sched1 = transitionSavePhase(cleanRes.state, {type: 'schedule', main: r1}, hooks);
    assert.equal(sched1.accepted, true);
    assert.equal(sched1.state.phase, SavePhase.SAVE_SCHEDULED);
    assert.deepEqual(sched1.state.state.main, r1);
    assert.equal(sched1.state.timer, 1);
    assert.equal(scheduled, 1);
    assert.equal(transitionSavePhase(sched1.state, {type: 'schedule', main: r1}, hooks).accepted, false);
    assert.equal(transitionSavePhase(sched1.state, {type: 'load', state: null}, hooks).accepted, false);

    const sched2 = transitionSavePhase(sched1.state, {type: 'schedule', main: r2}, hooks);
    assert.equal(sched2.accepted, true);
    assert.equal(sched2.state.phase, SavePhase.SAVE_SCHEDULED);
    assert.deepEqual(sched2.state.state.main, r2);
    assert.equal(sched2.state.timer, 1);
    assert.equal(scheduled, 1);

    // SaveScheduled -> mismatched timerFired refused; failing write enters RetryPending without timer.
    assert.equal(transitionSavePhase(sched2.state, {type: 'timerFired', timer: 999}, hooks).accepted, false);
    writeResult = false;
    const retry = transitionSavePhase(sched2.state, {type: 'timerFired', timer: 1}, hooks);
    assert.equal(retry.accepted, true);
    assert.equal(retry.state.phase, SavePhase.RETRY_PENDING);
    assert.equal('timer' in retry.state, false);
    assert.deepEqual(retry.state.state.main, r2);

    // RetryPending refuses timerFired and load; flush with succeeding write -> Clean; dedup holds.
    assert.equal(transitionSavePhase(retry.state, {type: 'timerFired', timer: 1}, hooks).accepted, false);
    assert.equal(transitionSavePhase(retry.state, {type: 'load', state: null}, hooks).accepted, false);
    writeResult = true;
    const flushedClean = transitionSavePhase(retry.state, {type: 'flush'}, hooks);
    assert.equal(flushedClean.accepted, true);
    assert.equal(flushedClean.state.phase, SavePhase.CLEAN);
    assert.equal(transitionSavePhase(flushedClean.state, {type: 'schedule', main: r2}, hooks).accepted, false);

    // SaveScheduled -> flush cancels timer and cleans; SaveScheduled -> unload cancels timer, writes, unloads.
    const r3 = {x: 60, y: 70, width: 1140, height: 760};
    const sched3 = transitionSavePhase(flushedClean.state, {type: 'schedule', main: r3}, hooks);
    assert.equal(sched3.state.phase, SavePhase.SAVE_SCHEDULED);
    const flushedFromSched = transitionSavePhase(sched3.state, {type: 'flush'}, hooks);
    assert.equal(flushedFromSched.accepted, true);
    assert.equal(flushedFromSched.state.phase, SavePhase.CLEAN);
    assert.deepEqual(cancelled, [2]);

    const r4 = {x: 90, y: 100, width: 1160, height: 780};
    const sched4 = transitionSavePhase(flushedFromSched.state, {type: 'schedule', main: r4}, hooks);
    assert.equal(sched4.state.phase, SavePhase.SAVE_SCHEDULED);
    const writesBeforeUnload = writes.length;
    const unloadedAgain = transitionSavePhase(sched4.state, {type: 'unload'}, hooks);
    assert.equal(unloadedAgain.accepted, true);
    assert.equal(unloadedAgain.state.phase, SavePhase.UNLOADED);
    assert.deepEqual(cancelled, [2, 3]);
    assert.equal(writes.length, writesBeforeUnload + 1);
    assert.deepEqual(parseState(writes[writes.length - 1]), {main: r4});

    // After unload, every save event is refused with zero writes and zero timers.
    const writesAfterUnload = writes.length;
    const scheduledAfterUnload = scheduled;
    assert.equal(transitionSavePhase(unloadedAgain.state, {type: 'schedule', main: r1}, hooks).accepted, false);
    assert.equal(transitionSavePhase(unloadedAgain.state, {type: 'flush', main: r1}, hooks).accepted, false);
    assert.equal(transitionSavePhase(unloadedAgain.state, {type: 'timerFired', timer: 3}, hooks).accepted, false);
    assert.equal(writes.length, writesAfterUnload);
    assert.equal(scheduled, scheduledAfterUnload);
});

test('tracker save phases retry failed writes and refuse saves after disable', () => {
    const main = makeWindow({mapped: true});
    const harness = makeHarness([main], null);
    assert.equal(harness.tracker.savePhase, SavePhase.UNLOADED);

    harness.tracker.enable(harness.display);
    assert.equal(harness.tracker.phase, WindowPhase.VISIBLE);
    assert.equal(harness.tracker.savePhase, SavePhase.CLEAN);

    // Move schedules save -> SaveScheduled.
    main.setFrame({x: 160, y: 180, width: 1200, height: 780});
    main.emit('position-changed');
    assert.equal(harness.tracker.savePhase, SavePhase.SAVE_SCHEDULED);

    // Simulated write failure moves to RetryPending.
    harness.setWriteResult(false);
    harness.runTimers(300);
    assert.equal(harness.tracker.savePhase, SavePhase.RETRY_PENDING);
    assert.equal(harness.writes.length, 0);

    // Re-enable writes and disable tracker -> final save flushes on unload.
    harness.setWriteResult(true);
    harness.tracker.disable();
    assert.equal(harness.tracker.savePhase, SavePhase.UNLOADED);
    assert.equal(harness.timers.size, 0);
    assert.equal(harness.writes.length, 1);
    assert.deepEqual(parseState(harness.writes[0]), {
        main: {x: 160, y: 180, width: 1200, height: 780},
    });

    // Events and disable after stop perform no writes or timers and stay Unloaded.
    main.setFrame({x: 220, y: 240, width: 1240, height: 800});
    main.emit('position-changed');
    harness.tracker.disable();
    assert.equal(harness.tracker.savePhase, SavePhase.UNLOADED);
    assert.equal(harness.timers.size, 0);
    assert.equal(harness.writes.length, 1);
});

test('poll retries a failed save without moving the window', () => {
    const main = makeWindow({mapped: true});
    const harness = makeHarness([main], null);
    harness.tracker.enable(harness.display);

    main.setFrame({x: 160, y: 180, width: 1200, height: 780});
    main.emit('position-changed');
    assert.equal(harness.tracker.savePhase, SavePhase.SAVE_SCHEDULED);

    harness.setWriteResult(false);
    harness.runTimers(300);
    assert.equal(harness.tracker.savePhase, SavePhase.RETRY_PENDING);
    assert.equal(harness.writes.length, 0);

    // Poll while writes still fail stays in RetryPending.
    harness.runTimers(1000);
    assert.equal(harness.tracker.savePhase, SavePhase.RETRY_PENDING);
    assert.equal(harness.writes.length, 0);

    // Restore write access and poll without moving the window.
    harness.setWriteResult(true);
    harness.runTimers(1000);
    assert.equal(harness.tracker.savePhase, SavePhase.CLEAN);
    assert.equal(harness.writes.length, 1);
    assert.deepEqual(parseState(harness.writes[0]), {
        main: {x: 160, y: 180, width: 1200, height: 780},
    });

    // Subsequent polls stay quiet while Clean.
    harness.runTimers(1000);
    assert.equal(harness.tracker.savePhase, SavePhase.CLEAN);
    assert.equal(harness.writes.length, 1);
});

test('poll retries a failed save after the window closes', () => {
    const main = makeWindow({mapped: true});
    const harness = makeHarness([main], null);
    harness.tracker.enable(harness.display);

    main.setFrame({x: 200, y: 210, width: 1180, height: 760});
    harness.setWriteResult(false);
    main.emit('unmanaged');
    assert.equal(harness.tracker.savePhase, SavePhase.RETRY_PENDING);
    assert.equal(harness.writes.length, 0);

    harness.setWriteResult(true);
    harness.runTimers(1000);
    assert.equal(harness.tracker.savePhase, SavePhase.CLEAN);
    assert.equal(harness.writes.length, 1);
    assert.deepEqual(parseState(harness.writes[0]), {
        main: {x: 200, y: 210, width: 1180, height: 760},
    });
});
