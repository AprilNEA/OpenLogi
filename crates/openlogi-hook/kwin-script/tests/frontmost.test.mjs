import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import test from 'node:test';
import vm from 'node:vm';

const here = path.dirname(fileURLToPath(import.meta.url));
const mainJs = path.join(
    here,
  '../openlogi-frontmost/contents/code/main.js',
);

function makeWindow(resourceClass) {
    const handlers = [];
    return {
        resourceClass,
        windowClassChanged: {
            connect(fn) {
                handlers.push(fn);
            },
            disconnect(fn) {
                const index = handlers.indexOf(fn);
                if (index >= 0) {
                    handlers.splice(index, 1);
                }
            },
        },
        _handlers: handlers,
        _emitClassChanged() {
            for (const fn of handlers) {
                fn();
            }
        },
    };
}

function loadCompanion(initial = null) {
    const dbusCalls = [];
    const activationHandlers = [];
    let activeWindow = initial;

    const workspace = {
        get activeWindow() {
            return activeWindow;
        },
        windowActivated: {
            connect(fn) {
                activationHandlers.push(fn);
            },
        },
    };

    function callDBus(...args) {
        dbusCalls.push(args);
    }

    vm.runInNewContext(readFileSync(mainJs, 'utf8'), {
        callDBus,
        workspace,
    });

    function activate(window) {
        activeWindow = window;
        for (const fn of activationHandlers) {
            fn(window);
        }
    }

    return {dbusCalls, activate};
}

function pushedClass(call) {
    return call[4];
}

test('the production script pushes the class for the active window at load', () => {
    const konsole = makeWindow('org.kde.konsole');
    const {dbusCalls} = loadCompanion(konsole);
    assert.equal(pushedClass(dbusCalls.at(-1)), 'org.kde.konsole');
});

test('focused window class changes without activation', () => {
    const {dbusCalls, activate} = loadCompanion();
    const libreoffice = makeWindow('soffice.bin');
    activate(libreoffice);
    dbusCalls.length = 0;
    libreoffice.resourceClass = 'libreoffice-calc';
    libreoffice._emitClassChanged();
    assert.deepEqual(
        dbusCalls.map(pushedClass),
        ['libreoffice-calc'],
        'windowClassChanged must push the new class without another activation',
    );
});

test('class watch reactivation', () => {
    const {dbusCalls, activate} = loadCompanion();
    const a = makeWindow('app.a');
    const b = makeWindow('app.b');
    activate(a);
    activate(b);
    activate(a);
    dbusCalls.length = 0;
    a.resourceClass = 'app.a.renamed';
    a._emitClassChanged();
    assert.deepEqual(
        dbusCalls.map(pushedClass),
        ['app.a.renamed'],
        'switching A → B → A must leave one handler on A, not two',
    );
    assert.equal(
        a._handlers.length,
        1,
        'reactivation must disconnect the previous class handler',
    );
});
