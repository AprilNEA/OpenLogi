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

export class WindowStateTracker {
    constructor({readState, writeState, scheduleTimeout, cancelTimeout, log = () => {}}) {
        this._readState = readState;
        this._writeState = writeState;
        this._scheduleTimeout = scheduleTimeout;
        this._cancelTimeout = cancelTimeout;
        this._log = log;
        this._display = null;
        this._main = null;
        this._pendingSignals = new Map();
        this._state = null;
        this._dirty = false;
        this._pollTimer = null;
        this._saveTimer = null;
        this._windowCreatedId = 0;
    }

    get phase() {
        return this._main?.lifecycle?.phase ?? null;
    }

    enable(display) {
        this._display = display;
        this._state = parseState(this._readState() ?? '');
        this._dirty = false;
        this._log(`OpenLogi window state: manager enabled (hasSaved=${Boolean(this._state?.main)})`);
        this._windowCreatedId = display.connect('window-created', (_display, window) => {
            this._onWindowCreated(window);
        });
        for (const window of display.list_all_windows())
            this._track(window);
        this._pollTimer = this._scheduleTimeout(POLL_PERIOD_MS, () => {
            this._poll();
            return true;
        });
    }

    disable() {
        this._save();
        if (this._saveTimer != null) {
            this._cancelTimeout(this._saveTimer);
            this._saveTimer = null;
        }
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
        if (this._pollTimer != null) {
            this._cancelTimeout(this._pollTimer);
            this._pollTimer = null;
        }
        if (this._windowCreatedId && this._display) {
            this._display.disconnect(this._windowCreatedId);
            this._windowCreatedId = 0;
        }
        this._display = null;
        this._state = null;
        this._dirty = false;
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
        return this._state?.main ?? null;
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
            if (this._remember(window))
                this._scheduleSave();
        } catch {
            return;
        }
    }

    _poll() {
        if (!this._main || !isVisible(this._main.lifecycle))
            return;
        const {window, lastFrame} = this._main;
        let frame;
        try {
            frame = window.get_frame_rect();
        } catch {
            return;
        }
        if (lastFrame && lastFrame.x === frame.x && lastFrame.y === frame.y &&
            lastFrame.width === frame.width && lastFrame.height === frame.height)
            return;
        this._main.lastFrame = {
            x: frame.x,
            y: frame.y,
            width: frame.width,
            height: frame.height,
        };
        if (this._remember(window))
            this._save();
    }

    _onUnmanaged(window) {
        if (!this._main || this._main.window !== window)
            return;
        if (isVisible(this._main.lifecycle)) {
            try {
                this._remember(window);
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
        this._save();
    }

    _remember(window) {
        if ((typeof window.get_maximized === 'function' && window.get_maximized() !== 0) ||
            window.maximized_horizontally || window.maximized_vertically)
            return false;
        const frame = window.get_frame_rect();
        if (frame.width <= 0 || frame.height <= 0)
            return false;
        const prev = this._state?.main;
        if (prev && prev.x === frame.x && prev.y === frame.y &&
            prev.width === frame.width && prev.height === frame.height)
            return false;
        this._state ??= {};
        this._state.main = {
            x: frame.x,
            y: frame.y,
            width: frame.width,
            height: frame.height,
        };
        this._dirty = true;
        return true;
    }

    _scheduleSave() {
        if (this._saveTimer != null)
            return;
        this._saveTimer = this._scheduleTimeout(SAVE_DELAY_MS, () => {
            this._saveTimer = null;
            this._save();
            return false;
        });
    }

    _save() {
        if (!this._dirty || !this._state)
            return;
        if (this._writeState(serializeState(this._state)))
            this._dirty = false;
    }
}
