// Pure window-state policy and lifecycle state machine for the GNOME extension.
// Kept free of GI imports so Node can exercise every transition and guard
// without a running shell.

import {RING_WM_CLASS} from './ringWindow.js';

export const MAIN_APP_ID = 'org.openlogi.openlogi';
export const MAIN_WINDOW_TITLE = 'OpenLogi';

const RESTORE_DELAY_MS = 350;
const RESTORE_FALLBACK_MS = 1600;
const REVEAL_DELAY_MS = 80;
const SAVE_DELAY_MS = 300;
const POLL_PERIOD_MS = 1000;

/// Transient OpenLogi pop-ups that should stay out of GNOME's attention
/// notifications and task lists (and out of persistent window tracking).
export const TRANSIENT_APP_IDS = new Set([
    'openlogi-lock-key-osd',
    'openlogi-notice',
    RING_WM_CLASS,
]);

/// Whether GNOME's "window is ready" attention notification should be
/// suppressed for `wmClass` (transient OSD/notice/ring surfaces).
export function shouldSuppressAttention(wmClass) {
    return TRANSIENT_APP_IDS.has(wmClass);
}

/// Replace `Main.windowAttentionHandler`'s display listeners so suppressed
/// OpenLogi windows never raise GNOME's "is ready" notification banner.
export function attachAttentionFilter(display, handler, token) {
    if (!display || !handler || !token ||
        typeof display.disconnectObject !== 'function' ||
        typeof display.connectObject !== 'function' ||
        typeof handler._onWindowDemandsAttention !== 'function')
        return false;

    display.disconnectObject(handler);
    const onDemandsAttention = (d, window) => {
        if (shouldSuppressAttention(window?.get_wm_class?.()))
            return;
        handler._onWindowDemandsAttention(d, window);
    };
    display.connectObject(
        'window-demands-attention', onDemandsAttention,
        'window-marked-urgent', onDemandsAttention,
        token);
    return true;
}

/// Restore `Main.windowAttentionHandler`'s stock display listeners.
export function detachAttentionFilter(display, handler, token) {
    if (!display || !handler || !token)
        return;
    if (typeof display.disconnectObject === 'function')
        display.disconnectObject(token);
    if (typeof display.connectObject === 'function' &&
        typeof handler._onWindowDemandsAttention === 'function') {
        const bound = handler._onWindowDemandsAttention.bind(handler);
        display.connectObject(
            'window-demands-attention', bound,
            'window-marked-urgent', bound,
            handler);
    }
}

/// True only for OpenLogi's main settings window. Checks `get_wm_class()` first
/// so unrelated windows never have `get_title()` read, and matches the main
/// window's fixed `'OpenLogi'` title so auxiliary dialogs sharing `MAIN_APP_ID`
/// (e.g. Settings, Add Device) are left untouched.
export function isMainWindow(window) {
    if (window?.get_wm_class?.() !== MAIN_APP_ID)
        return false;
    return window?.get_title?.() === MAIN_WINDOW_TITLE;
}

/// Whether `window` might still resolve to the main window once its Wayland
/// properties finish arriving. Never reads `get_title()` for non-OpenLogi
/// windows.
export function mayBecomeMainWindow(window) {
    const wmClass = window?.get_wm_class?.();
    if (!wmClass)
        return true;
    if (wmClass !== MAIN_APP_ID)
        return false;
    const title = window?.get_title?.();
    return !title || title === MAIN_WINDOW_TITLE;
}

const finite = value => typeof value === 'number' && Number.isFinite(value);

function rectangle(value) {
    if (!value || !finite(value.x) || !finite(value.y) ||
        !finite(value.width) || !finite(value.height) ||
        value.width <= 0 || value.height <= 0)
        return null;
    return {x: value.x, y: value.y, width: value.width, height: value.height};
}

function sameRect(a, b) {
    return Boolean(a && b &&
        a.x === b.x && a.y === b.y &&
        a.width === b.width && a.height === b.height);
}

/// The saved state, with any half-invalid entry dropped. Null when nothing is
/// usable, so a corrupt file behaves as no state rather than as zeroes.
export function parseState(encoded) {
    let raw;
    try {
        raw = JSON.parse(encoded);
    } catch {
        return null;
    }
    if (!raw || typeof raw !== 'object')
        return null;
    const main = rectangle(raw.main);
    return main ? {main} : null;
}

export function serializeState(state) {
    return `${JSON.stringify(state, null, 2)}\n`;
}

export const WindowPhase = Object.freeze({
    AWAITING_MAP: 'AwaitingMap',
    HIDDEN_RESTORING: 'HiddenRestoring',
    VISIBLE: 'Visible',
    STOPPED: 'Stopped',
});

export function createAwaitingMapState(window, actor = null, previousOpacity = null) {
    return {
        phase: WindowPhase.AWAITING_MAP,
        window,
        actor,
        previousOpacity,
        restoreTimers: new Set(),
    };
}

export function isMainOwned(state) {
    return Boolean(state && state.phase !== WindowPhase.STOPPED);
}

export function isVisible(state) {
    return Boolean(state && state.phase === WindowPhase.VISIBLE);
}

function restoreActorOpacity(actor, previousOpacity) {
    if (!actor || previousOpacity == null)
        return;
    try {
        actor.opacity = previousOpacity;
    } catch {
        // The actor was destroyed before the reveal or stop ran.
    }
}

function clearTimers(timers, clearTimer) {
    if (!timers || !clearTimer)
        return;
    for (const timer of timers)
        clearTimer(timer);
    timers.clear();
}

/// Single transition authority for the tracked main window's lifecycle.
/// Refuses illegal transitions (including any transition out of `Stopped`)
/// without side effects and restores hidden actor opacity whenever leaving a
/// hidden phase.
export function transitionWindowPhase(state, event, hooks = {}) {
    if (!state || !event)
        return {accepted: false, state};

    const {clearTimer, moveResize, scheduleReveal} = hooks;

    switch (state.phase) {
    case WindowPhase.AWAITING_MAP:
        if (event.type === 'restore') {
            if (!event.target) {
                clearTimers(state.restoreTimers, clearTimer);
                restoreActorOpacity(state.actor, state.previousOpacity);
                return {accepted: true, state: {phase: WindowPhase.VISIBLE, window: state.window}};
            }
            if (event.windowMapped === false)
                return {accepted: false, state};

            let actor = state.actor ?? state.window?.get_compositor_private?.() ?? null;
            let previousOpacity = state.previousOpacity;
            if (actor) {
                if (previousOpacity == null)
                    previousOpacity = actor.opacity ?? 255;
                try {
                    actor.opacity = 0;
                } catch {
                    actor = null;
                    previousOpacity = null;
                }
            }
            moveResize?.(state.window, event.target);
            clearTimers(state.restoreTimers, clearTimer);
            if (actor) {
                const revealTimer = scheduleReveal?.() ?? null;
                return {
                    accepted: true,
                    state: {
                        phase: WindowPhase.HIDDEN_RESTORING,
                        window: state.window,
                        actor,
                        previousOpacity,
                        revealTimer,
                    },
                };
            }
            return {accepted: true, state: {phase: WindowPhase.VISIBLE, window: state.window}};
        }
        if (event.type === 'stop') {
            clearTimers(state.restoreTimers, clearTimer);
            restoreActorOpacity(state.actor, state.previousOpacity);
            return {accepted: true, state: {phase: WindowPhase.STOPPED, window: state.window}};
        }
        return {accepted: false, state};

    case WindowPhase.HIDDEN_RESTORING:
        if (event.type === 'reveal') {
            if (event.cancelTimer !== false && state.revealTimer != null)
                clearTimer?.(state.revealTimer);
            restoreActorOpacity(state.actor, state.previousOpacity);
            return {accepted: true, state: {phase: WindowPhase.VISIBLE, window: state.window}};
        }
        if (event.type === 'stop') {
            if (state.revealTimer != null)
                clearTimer?.(state.revealTimer);
            restoreActorOpacity(state.actor, state.previousOpacity);
            return {accepted: true, state: {phase: WindowPhase.STOPPED, window: state.window}};
        }
        return {accepted: false, state};

    case WindowPhase.VISIBLE:
        if (event.type === 'stop')
            return {accepted: true, state: {phase: WindowPhase.STOPPED, window: state.window}};
        return {accepted: false, state};

    case WindowPhase.STOPPED:
        return {accepted: false, state};

    default:
        return {accepted: false, state};
    }
}

export const SavePhase = Object.freeze({
    UNLOADED: 'Unloaded',
    CLEAN: 'Clean',
    SAVE_SCHEDULED: 'SaveScheduled',
    RETRY_PENDING: 'RetryPending',
});

export function createUnloadedSaveState() {
    return {phase: SavePhase.UNLOADED};
}

export function savedMainFrame(saveState) {
    return saveState && saveState.phase !== SavePhase.UNLOADED
        ? (saveState.state?.main ?? null)
        : null;
}

/// Single transition authority for saved-geometry persistence. Each `SavePhase`
/// variant carries only the data needed in that phase, and illegal transitions
/// (including any save or schedule while `Unloaded`) are refused without side
/// effects.
export function transitionSavePhase(saveState, event, hooks = {}) {
    if (!saveState || !event)
        return {accepted: false, state: saveState};

    const {scheduleSave, cancelTimer, writeState} = hooks;
    const persist = nextState => {
        const ok = Boolean(writeState?.(serializeState(nextState)));
        return ok
            ? {phase: SavePhase.CLEAN, state: nextState}
            : {phase: SavePhase.RETRY_PENDING, state: nextState};
    };

    switch (saveState.phase) {
    case SavePhase.UNLOADED:
        if (event.type === 'load') {
            const main = rectangle(event.state?.main);
            const state = main ? {main} : null;
            return {accepted: true, state: {phase: SavePhase.CLEAN, state}};
        }
        return {accepted: false, state: saveState};

    case SavePhase.CLEAN:
        if (event.type === 'schedule') {
            const rect = rectangle(event.main);
            if (!rect || sameRect(saveState.state?.main, rect))
                return {accepted: false, state: saveState};
            const nextState = {main: rect};
            const timer = scheduleSave?.() ?? null;
            if (timer == null)
                return {accepted: true, state: {phase: SavePhase.RETRY_PENDING, state: nextState}};
            return {
                accepted: true,
                state: {phase: SavePhase.SAVE_SCHEDULED, state: nextState, timer},
            };
        }
        if (event.type === 'flush') {
            const rect = rectangle(event.main);
            if (!rect || sameRect(saveState.state?.main, rect))
                return {accepted: false, state: saveState};
            return {accepted: true, state: persist({main: rect})};
        }
        if (event.type === 'unload')
            return {accepted: true, state: createUnloadedSaveState()};
        return {accepted: false, state: saveState};

    case SavePhase.SAVE_SCHEDULED:
        if (event.type === 'schedule') {
            const rect = rectangle(event.main);
            if (!rect || sameRect(saveState.state.main, rect))
                return {accepted: false, state: saveState};
            return {
                accepted: true,
                state: {
                    phase: SavePhase.SAVE_SCHEDULED,
                    state: {main: rect},
                    timer: saveState.timer,
                },
            };
        }
        if (event.type === 'timerFired') {
            if (event.timer != null && event.timer !== saveState.timer)
                return {accepted: false, state: saveState};
            return {accepted: true, state: persist(saveState.state)};
        }
        if (event.type === 'flush') {
            const rect = event.main !== undefined ? rectangle(event.main) : null;
            const nextState = rect ? {main: rect} : saveState.state;
            cancelTimer?.(saveState.timer);
            return {accepted: true, state: persist(nextState)};
        }
        if (event.type === 'unload') {
            cancelTimer?.(saveState.timer);
            writeState?.(serializeState(saveState.state));
            return {accepted: true, state: createUnloadedSaveState()};
        }
        return {accepted: false, state: saveState};

    case SavePhase.RETRY_PENDING:
        if (event.type === 'schedule') {
            const rect = rectangle(event.main);
            if (!rect)
                return {accepted: false, state: saveState};
            const nextState = {main: rect};
            const timer = scheduleSave?.() ?? null;
            if (timer == null)
                return {accepted: true, state: {phase: SavePhase.RETRY_PENDING, state: nextState}};
            return {
                accepted: true,
                state: {phase: SavePhase.SAVE_SCHEDULED, state: nextState, timer},
            };
        }
        if (event.type === 'flush') {
            const rect = event.main !== undefined ? rectangle(event.main) : null;
            const nextState = rect ? {main: rect} : saveState.state;
            return {accepted: true, state: persist(nextState)};
        }
        if (event.type === 'unload') {
            writeState?.(serializeState(saveState.state));
            return {accepted: true, state: createUnloadedSaveState()};
        }
        return {accepted: false, state: saveState};

    default:
        return {accepted: false, state: saveState};
    }
}

export class WindowStateTracker {
    constructor({readState, writeState, scheduleTimeout, cancelTimeout, log = () => {}}) {
        this._readState = readState;
        this._writeState = writeState;
        this._scheduleTimeout = scheduleTimeout;
        this._cancelTimeout = cancelTimeout;
        this._log = log;
        this._session = null;
        this._main = null;
        this._pendingSignals = new Map();
        this._saveState = createUnloadedSaveState();
    }

    get phase() {
        return this._main?.lifecycle?.phase ?? null;
    }

    get savePhase() {
        return this._saveState.phase;
    }

    enable(display) {
        if (this._session)
            return;
        const loaded = parseState(this._readState() ?? '');
        this._transitionSave({type: 'load', state: loaded});
        this._log(`OpenLogi window state: manager enabled (hasSaved=${Boolean(this._target())})`);
        const windowCreatedId = display.connect('window-created', (_display, window) => {
            this._onWindowCreated(window);
        });
        const pollTimer = this._scheduleTimeout(POLL_PERIOD_MS, () => {
            this._poll();
            return true;
        });
        this._session = {display, windowCreatedId, pollTimer};
        for (const window of display.list_all_windows())
            this._track(window);
    }

    disable() {
        this._transitionSave({type: 'unload'});
        for (const window of [...this._pendingSignals.keys()])
            this._clearPendingSignals(window);
        if (this._main) {
            const {window, signalIds, lifecycle} = this._main;
            this._disconnectSignals(window, signalIds);
            const result = transitionWindowPhase(lifecycle, {type: 'stop'}, {
                clearTimer: id => this._cancelTimeout(id),
            });
            this._main.lifecycle = result.state;
            this._main = null;
        }
        if (this._session) {
            const {display, pollTimer, windowCreatedId} = this._session;
            this._session = null;
            if (pollTimer != null)
                this._cancelTimeout(pollTimer);
            if (windowCreatedId && display)
                display.disconnect(windowCreatedId);
        }
    }

    _transitionSave(event) {
        const result = transitionSavePhase(this._saveState, event, {
            scheduleSave: () => {
                let timerId = null;
                timerId = this._scheduleTimeout(SAVE_DELAY_MS, () => {
                    this._transitionSave({type: 'timerFired', timer: timerId});
                    return false;
                });
                return timerId;
            },
            cancelTimer: id => this._cancelTimeout(id),
            writeState: encoded => this._writeState(encoded),
        });
        this._saveState = result.state;
        return result;
    }

    _onWindowCreated(window) {
        this._track(window);
        if (this._main?.window === window || isMainOwned(this._main?.lifecycle))
            return;
        if (!mayBecomeMainWindow(window))
            return;
        const pending = [];
        for (const property of ['notify::wm-class', 'notify::title']) {
            try {
                pending.push(window.connect(property, () => {
                    if (!mayBecomeMainWindow(window)) {
                        this._clearPendingSignals(window);
                        return;
                    }
                    this._track(window);
                }));
            } catch {
                // Property notification unavailable in minimal test doubles.
            }
        }
        pending.push(window.connect('unmanaged', () => {
            this._clearPendingSignals(window);
        }));
        this._pendingSignals.set(window, pending);
    }

    _clearPendingSignals(window) {
        const ids = this._pendingSignals.get(window);
        if (!ids)
            return;
        this._pendingSignals.delete(window);
        this._disconnectSignals(window, ids);
    }

    _disconnectSignals(window, ids) {
        for (const id of ids) {
            try {
                window.disconnect(id);
            } catch {
                // The window went away while disconnecting.
            }
        }
    }

    _track(window) {
        if (isMainOwned(this._main?.lifecycle)) {
            this._clearPendingSignals(window);
            return;
        }
        if (!isMainWindow(window))
            return;
        this._clearPendingSignals(window);

        const target = this._target();
        let actor = null;
        let previousOpacity = null;
        if (target) {
            actor = window.get_compositor_private?.() ?? null;
            if (actor) {
                previousOpacity = actor.opacity ?? 255;
                actor.opacity = 0;
            }
        }

        const lifecycle = createAwaitingMapState(window, actor, previousOpacity);
        const signalIds = [
            window.connect('position-changed', () => this._onChanged(window)),
            window.connect('size-changed', () => this._onChanged(window)),
            window.connect('unmanaged', () => this._onUnmanaged(window)),
        ];
        try {
            signalIds.push(window.connect('notify::mapped', () => {
                if (window.mapped)
                    this._restore(window);
            }));
        } catch {
            // Mapped signal unavailable.
        }

        this._main = {window, lifecycle, signalIds, lastFrame: null};
        this._restore(window);
        if (this._main?.lifecycle?.phase === WindowPhase.AWAITING_MAP)
            this._scheduleRestoreRetries(window);
    }

    _target() {
        return savedMainFrame(this._saveState);
    }

    _scheduleRestoreRetries(window) {
        for (const delay of [RESTORE_DELAY_MS, RESTORE_FALLBACK_MS]) {
            const timers = this._main?.lifecycle?.restoreTimers;
            if (!timers)
                return;
            const timer = this._scheduleTimeout(delay, () => {
                timers.delete(timer);
                this._restore(window);
                return false;
            });
            timers.add(timer);
        }
    }

    _restore(window) {
        if (!this._main || this._main.window !== window)
            return;
        const target = this._target();
        const result = transitionWindowPhase(this._main.lifecycle, {
            type: 'restore',
            target,
            windowMapped: window.mapped,
        }, {
            clearTimer: id => this._cancelTimeout(id),
            moveResize: (win, rect) => {
                win.move_resize_frame(true, rect.x, rect.y, rect.width, rect.height);
            },
            scheduleReveal: () => this._scheduleTimeout(REVEAL_DELAY_MS, () => {
                this._reveal(window);
                return false;
            }),
        });
        this._main.lifecycle = result.state;
        if (result.accepted)
            this._log(`OpenLogi window state: restored main (${result.state.phase})`);
    }

    _reveal(window) {
        if (!this._main || this._main.window !== window)
            return;
        const result = transitionWindowPhase(this._main.lifecycle, {
            type: 'reveal',
            cancelTimer: false,
        }, {
            clearTimer: id => this._cancelTimeout(id),
        });
        this._main.lifecycle = result.state;
    }

    _normalFrame(window, frame = window.get_frame_rect()) {
        if ((typeof window.get_maximized === 'function' && window.get_maximized() !== 0) ||
            window.maximized_horizontally || window.maximized_vertically)
            return null;
        return rectangle(frame);
    }

    _onChanged(window) {
        if (!this._main || this._main.window !== window || !isVisible(this._main.lifecycle))
            return;
        try {
            const frame = window.get_frame_rect();
            this._main.lastFrame = {
                x: frame.x,
                y: frame.y,
                width: frame.width,
                height: frame.height,
            };
            const normal = this._normalFrame(window, frame);
            if (normal)
                this._transitionSave({type: 'schedule', main: normal});
        } catch {
            return;
        }
    }

    _poll() {
        if (!this._main || !isVisible(this._main.lifecycle)) {
            if (this._saveState.phase === SavePhase.RETRY_PENDING)
                this._transitionSave({type: 'flush'});
            return;
        }
        const {window, lastFrame} = this._main;
        let frame;
        try {
            frame = window.get_frame_rect();
        } catch {
            if (this._saveState.phase === SavePhase.RETRY_PENDING)
                this._transitionSave({type: 'flush'});
            return;
        }
        if (lastFrame && lastFrame.x === frame.x && lastFrame.y === frame.y &&
            lastFrame.width === frame.width && lastFrame.height === frame.height) {
            if (this._saveState.phase === SavePhase.RETRY_PENDING)
                this._transitionSave({type: 'flush'});
            return;
        }
        this._main.lastFrame = {
            x: frame.x,
            y: frame.y,
            width: frame.width,
            height: frame.height,
        };
        const normal = this._normalFrame(window, frame);
        if (normal)
            this._transitionSave({type: 'flush', main: normal});
        else if (this._saveState.phase === SavePhase.RETRY_PENDING)
            this._transitionSave({type: 'flush'});
    }

    _onUnmanaged(window) {
        if (!this._main || this._main.window !== window)
            return;
        let normal = null;
        if (isVisible(this._main.lifecycle)) {
            try {
                normal = this._normalFrame(window);
            } catch {
                // Keep the last remembered geometry.
            }
        }
        this._disconnectSignals(window, this._main.signalIds);
        const result = transitionWindowPhase(this._main.lifecycle, {type: 'stop'}, {
            clearTimer: id => this._cancelTimeout(id),
        });
        this._main.lifecycle = result.state;
        this._main = null;
        this._transitionSave(normal ? {type: 'flush', main: normal} : {type: 'flush'});
    }
}
