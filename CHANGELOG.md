# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.9.2] - 2027-01-02

### Added

- *(gui)* edit workflow steps across binding surfaces
- *(inject)* type Linux text through session transports
- *(inject)* type Unicode text with Windows SendInput
- *(inject)* serialize text actions off the input worker
- *(inject)* accept TypeText in the inject_action example
- *(gui)* recognize the openlogi@beta homebrew cask ([#3013](https://github.com/AprilNEA/OpenLogi/pull/3013))
- *(proofs)* prove that Flow computers agree on who holds a device
- *(proofs)* prove card spreading and clipboard sync
- *(proofs)* prove reply matching, write order and the pairing code
- *(gui)* choose a button's mode from one list
- *(gui)* make hold and drag a button mode, like gestures
- *(agent)* move the pointer during a drag hold, with an option to lock it
- *(gui)* offer hold and drag on Back and Forward
- *(agent)* hold Back/Forward and drag to play a trackpad swipe
- *(overlay)* show the lock-key and backlight indicators at the bottom of the screen ([#3005](https://github.com/AprilNEA/OpenLogi/pull/3005))
- *(core,inject)* emit mouse buttons 6-9 as pickable actions
- *(proofs)* cover keyboard leaders that pass another row
- *(proofs)* prove that keyboard leaders never cross
- *(proofs)* prove lock order, label leaders, glide and flow entry
- *(macos)* add microphone indicator appearance settings
- *(macos)* add microphone mute indicator
- *(inject)* add microphone mute action
- *(flow)* take copied text along when the pointer crosses ([#2984](https://github.com/AprilNEA/OpenLogi/pull/2984))
- *(tray)* open menu bar settings from the recovery alert
- *(gui)* install a downloaded update when the app quits ([#2970](https://github.com/AprilNEA/OpenLogi/pull/2970))
- *(gui)* lead the device page with the device itself
- *(gui)* give card titles and setting captions their own type steps
- *(gui)* lay the device page out in two columns
- *(flow)* let devices that miss a crossing catch up ([#2969](https://github.com/AprilNEA/OpenLogi/pull/2969))

### Fixed

- *(inject)* check HIDEvent's methods before building a dock swipe
- *(hook)* report the real error when the windows mouse hook fails
- *(deps)* update openlogi-async-hid to 0.5.3-openlogi.3
- *(config)* drop devices saved under a misread serial
- *(agent)* maximize satisfied scroll inversion preferences
- *(agent)* resolve adopted device keys before config reload
- *(core)* preserve device settings across identity adoption
- *(agent)* signal only the old IPC peer during takeover
- *(agent)* retain DPI shift restores through precision and reconnect
- *(core)* cancel sideways swipe corrections and saturate paused travel
- *(hook)* classify Linux pointer motion by complete report
- *(gui)* repaint image builds invalidated by downloads
- *(gui)* keep device settings fresh across concurrent requests
- *(agent)* publish settings changes after background writes
- *(agent)* admit setting requests in arrival order
- *(agent)* tie the DPI a drag starts by to the mouse's connection
- *(agent)* scale the drag start by the DPI the mouse is at
- *(flow)* ignore peer messages older than a device's last move
- *(flow)* free a device whose holder let go before it said so
- *(flow)* bring a keyboard back to its mouse after any crossing
- *(agent)* give each captured control one owner until its write ends
- *(agent)* drop a linked host switch that cannot start within 5 seconds
- *(agent)* restore settings and key capture after a wake or a re-enable
- *(agent)* release every key and button that an input hook pressed
- *(agent)* keep a wheel alive after its full queue was cancelled
- *(agent)* keep the accepted Disable Keys choice across a reconnect
- *(light)* settle overlapping light writes on what the light accepted
- *(agent)* retry an input hook that failed to install the first time
- *(config)* read, apply and publish one config reload at a time
- *(clipboard)* count only changes seen under the lock as our own write
- *(gui)* point Bluetooth users to system settings in Add Device ([#2975](https://github.com/AprilNEA/OpenLogi/pull/2975))
- *(i18n)* keep workflow delay units visible
- *(device)* list two lights that report no serial number ([#3015](https://github.com/AprilNEA/OpenLogi/pull/3015))
- *(camera)* normalize driver control bounds at construction
- *(overlay)* read the raw window handle on windows
- *(gui)* fence device write replies with shared identities
- *(core)* gate file migration gesture re-export
- *(core)* validate capability lists during deserialization
- *(core)* preserve keypad pages when folding device settings
- *(overlay)* apply shared popup policy to every indicator
- *(core)* share battery presentation and retain charging zero readings
- *(linux)* share absolute-only XDG data search paths
- *(hook)* reject empty wlroots foreground app identifiers
- *(gui)* require persistent identities for device settings
- *(gui)* persist camera control batches as one transaction
- *(gui)* defer sleeping device reads and retry failures on wake
- *(assets)* resolve side renders through depot variant candidates
- *(linux)* refresh uinput access in package lifecycle
- *(gui)* validate ring inputs and hide unsupported scripts
- *(gui)* use readable permission error text
- *(gui)* render camera value dialog actions
- *(cli)* restore diagnostic settings before checking readback
- *(camera)* match USB location before seizing and reject truncated writes
- *(agent)* preserve sparse gesture clicks and ignore unbound swipes
- *(agent)* preserve physical light adjustments across camera changes
- *(agent)* respect disabled devices and enriched identities
- *(hid)* filter receiver nodes before opening channels
- *(hid)* restart keyboard capture after failed wake diversion
- *(hid)* recognize named easy-switch slots as paired
- *(inject)* create the linux injector before reading its layout
- *(inject)* keep the last known layout while a linux desktop stalls
- *(linux)* let the flatpak ask kde for the active keyboard layout
- *(inject)* resolve a linux chord once, into the keys it presses
- *(inject)* press the keys that type a shortcut under the user's layout on linux
- *(inject)* measure a three-finger drag's exit speed by time
- *(ipc,core)* number drag holds after the tagged betas
- *(inject)* post a drag frame whole or not at all
- *(gui)* hide the swipe choice where the mouse cannot play it
- *(inject)* end a caught glide before the new touch begins
- *(agent)* start a drag hold after the same hand movement at every DPI
- *(inject)* drain what each drag-hold event autoreleases
- *(gui)* keep the swipe when the current mode is picked again
- *(inject)* start a new touch when a two-finger drag turns back
- *(gui)* leave an app-overridden button's swipe off its callout
- *(inject)* keep the pointer still during drag holds
- *(agent)* gate drag holds on raw XY and give their lifecycle one owner
- *(agent)* keep drag holds click-only where no swipe can play
- *(agent)* keep a drag hold through a Space switch
- correct scrolling, pairing, and device setting bugs ([#3009](https://github.com/AprilNEA/OpenLogi/pull/3009))
- *(gui)* route keyboard leaders between the media keys
- *(gui)* keep keyboard cards on screen and their leaders uncrossed
- *(gui)* uncross the leaders of crowded mouse labels
- *(device)* read fn lock from the keyboard's current host slot ([#3008](https://github.com/AprilNEA/OpenLogi/pull/3008))
- *(inject)* serialize microphone mute toggles
- *(flow)* keep computers connected when a Flow setting changes ([#2983](https://github.com/AprilNEA/OpenLogi/pull/2983))
- *(tray)* offer to restore a missing macos menu bar icon
- *(assets)* keep key markers when an image canvas is fractional or missing ([#2993](https://github.com/AprilNEA/OpenLogi/pull/2993))
- *(agent)* keep wheel inversion steady across reconnects ([#2330](https://github.com/AprilNEA/OpenLogi/pull/2330))
- *(gui)* read Disable Keys over the keyboard's new connection ([#2992](https://github.com/AprilNEA/OpenLogi/pull/2992))
- *(windows)* make restart to update work with trellix endpoint security ([#2990](https://github.com/AprilNEA/OpenLogi/pull/2990))
- *(inject)* drain the autorelease pool after posting macos events ([#2925](https://github.com/AprilNEA/OpenLogi/pull/2925))
- *(hid)* repeat a known device's feature-table walk hourly, not every other scan ([#2724](https://github.com/AprilNEA/OpenLogi/pull/2724))
- *(nix)* defer to the programs.openlogi options nixpkgs now declares ([#2587](https://github.com/AprilNEA/OpenLogi/pull/2587))
- *(deps)* update openlogi-async-hid to 0.5.3-openlogi.2 ([#2986](https://github.com/AprilNEA/OpenLogi/pull/2986))
- *(assets)* match a keyboard whose ids several depots share by its name ([#2985](https://github.com/AprilNEA/OpenLogi/pull/2985))
- *(gui)* make the selected tab visible on light panels

## [0.9.1] - 2026-12-30

### Added

- *(hook)* deliver function-row keys to the remapper on Linux ([#2865](https://github.com/AprilNEA/OpenLogi/pull/2865))
- *(gui,hook)* persist main window geometry and GNOME placement ([#2768](https://github.com/AprilNEA/OpenLogi/pull/2768))
- *(flow)* show why edges cannot switch from this computer ([#2394](https://github.com/AprilNEA/OpenLogi/pull/2394))
- *(hook)* add a KWin frontmost-window backend for Plasma Wayland ([#1003](https://github.com/AprilNEA/OpenLogi/pull/1003))
- *(gui)* list every receiver slot in Settings ([#1804](https://github.com/AprilNEA/OpenLogi/pull/1804))
- *(cli)* add api reload command ([#2705](https://github.com/AprilNEA/OpenLogi/pull/2705))
- *(keyboard)* support CustomShortcut in function row & action ring power-user editors ([#2508](https://github.com/AprilNEA/OpenLogi/pull/2508))
- *(agent)* take OpenLogi control of any onboard-profiles mouse ([#2336](https://github.com/AprilNEA/OpenLogi/pull/2336))
- *(gui)* expose the thumb-wheel tap as its own action picker ([#1441](https://github.com/AprilNEA/OpenLogi/pull/1441))
- *(gui)* restyle the app and fold window controls into the top bar ([#2190](https://github.com/AprilNEA/OpenLogi/pull/2190))
- *(overlay)* close the actions ring on a right click ([#2533](https://github.com/AprilNEA/OpenLogi/pull/2533))
- *(gui)* pick a custom keyboard lighting color ([#2666](https://github.com/AprilNEA/OpenLogi/pull/2666))
- *(desktop)* bind each thumb-wheel direction to any action ([#2675](https://github.com/AprilNEA/OpenLogi/pull/2675))
- *(agent)* bind easy-switch channels to buttons and ring slots ([#2068](https://github.com/AprilNEA/OpenLogi/pull/2068))
- *(i18n)* translate the menu-bar menu's newest strings in every locale
- *(tray)* change device settings and list webcams from the menu-bar item
- *(camera)* report which cameras another process captures from
- *(gui)* open a camera's preview or its settings from an openlogi:// link
- *(agent-core)* change and save Fn lock, disabled keys and lights from inside the agent
- *(agent)* show issues, devices, the current app and Flow in the menu-bar menu
- *(ipc)* tell the settings app which config revision the agent loaded
- *(agent)* change and save device settings from inside the agent
- *(gui)* open a device, Add Device, an app profile or Flow from openlogi:// links
- *(core)* accept keypad keys in custom shortcuts ([#1963](https://github.com/AprilNEA/OpenLogi/pull/1963))
- *(binding)* add HoldModifier for bare-modifier holds ([#1363](https://github.com/AprilNEA/OpenLogi/pull/1363))
- *(gui)* guide the agent's macOS grants with a drag panel ([#2492](https://github.com/AprilNEA/OpenLogi/pull/2492))
- *(device)* divert the Gestures2 thumb wheel without 0x2150 ([#2038](https://github.com/AprilNEA/OpenLogi/pull/2038))
- *(gui)* give hand-rolled controls press feedback
- *(cli)* add diag hidpp to call a hid++ 2.0 feature with raw parameters ([#2426](https://github.com/AprilNEA/OpenLogi/pull/2426))
- *(gui)* edit linked Easy-Switch devices from the Device tab ([#2043](https://github.com/AprilNEA/OpenLogi/pull/2043))
- *(cli)* add diag zones to map a keyboard's per-key zones ([#2384](https://github.com/AprilNEA/OpenLogi/pull/2384))
- *(gui)* name G-key profiles from the M-key cards ([#1240](https://github.com/AprilNEA/OpenLogi/pull/1240))
- *(keyboard)* bind G-series G-keys and M profiles over 0x8010 ([#1239](https://github.com/AprilNEA/OpenLogi/pull/1239))
- *(core)* add the G903 LIGHTSPEED gaming layout ([#2186](https://github.com/AprilNEA/OpenLogi/pull/2186))
- *(gui)* grant Linux input-device access from Settings
- *(linux)* install the udev rules as root through pkexec

### Changed

- *(macos)* avoid repeated full pointer lookups over transient windows ([#2931](https://github.com/AprilNEA/OpenLogi/pull/2931))
- *(flow)* reduce Bolt handoff latency ([#2595](https://github.com/AprilNEA/OpenLogi/pull/2595))
- optimize desktop, pointer watcher, HID probing, and Actions Ring latency ([#2782](https://github.com/AprilNEA/OpenLogi/pull/2782))
- *(pointer)* event-driven pointer-context watcher on Windows ([#2197](https://github.com/AprilNEA/OpenLogi/pull/2197))

### Fixed

- *(release)* keep beta tags from splitting a stable changelog section
- *(gui)* activate a linked device before its page can open
- *(flow)* hand devices over without waiting for other device writes ([#2950](https://github.com/AprilNEA/OpenLogi/pull/2950))
- *(deps)* update quinn-proto and quinn-udp for RustSec security advisories ([#2872](https://github.com/AprilNEA/OpenLogi/pull/2872))
- *(desktop)* show an old wired direct device as a cable ([#2759](https://github.com/AprilNEA/OpenLogi/pull/2759))
- *(linux)* enable HID++ side-button gestures ([#2936](https://github.com/AprilNEA/OpenLogi/pull/2936))
- *(agent)* allow opting into XWayland for the Actions Ring overlay ([#2956](https://github.com/AprilNEA/OpenLogi/pull/2956))
- *(desktop)* order fallback side buttons like the hardware ([#2761](https://github.com/AprilNEA/OpenLogi/pull/2761))
- *(gui)* scroll the actions ring list when the page overflows ([#2937](https://github.com/AprilNEA/OpenLogi/pull/2937))
- *(inject)* use left-sided modifier VKs and Ctrl-before-Win on Windows ([#2869](https://github.com/AprilNEA/OpenLogi/pull/2869))
- *(i18n)* translate the receiver overview and new Flow messages in Czech ([#2757](https://github.com/AprilNEA/OpenLogi/pull/2757))
- *(agent)* release leaked diversions on keyboards with no bound keys ([#2939](https://github.com/AprilNEA/OpenLogi/pull/2939))
- *(device,agent,gui)* release leaked 0x1b04 diversions and quit the GUI with the agent ([#2496](https://github.com/AprilNEA/OpenLogi/pull/2496))
- *(flow)* agree with peers on which computer holds a device ([#2920](https://github.com/AprilNEA/OpenLogi/pull/2920))
- *(gui)* wrap detail rail labels before truncating them ([#2914](https://github.com/AprilNEA/OpenLogi/pull/2914))
- *(inject)* hold remapped mouse clicks on linux ([#2903](https://github.com/AprilNEA/OpenLogi/pull/2903))
- *(i18n)* translate the Turkish strings left in English ([#2905](https://github.com/AprilNEA/OpenLogi/pull/2905))
- *(overlay)* place the Actions Ring in GPUI's logical pixels on X11 ([#2868](https://github.com/AprilNEA/OpenLogi/pull/2868))
- *(gui)* lock pan and tilt at minimum zoom on a digital pan/tilt camera ([#2878](https://github.com/AprilNEA/OpenLogi/pull/2878))
- *(agent)* recover mouse controls and settings after a failed wake write ([#2892](https://github.com/AprilNEA/OpenLogi/pull/2892))
- *(agent)* notice an Input Monitoring grant revoked after launch ([#2890](https://github.com/AprilNEA/OpenLogi/pull/2890))
- *(agent)* back off keyboard capture while the keyboard is offline ([#2910](https://github.com/AprilNEA/OpenLogi/pull/2910))
- *(ci)* resolve SC2337 in .agents/setup and cargo-deny lockfile advisories ([#2789](https://github.com/AprilNEA/OpenLogi/pull/2789))
- *(agent)* add XDG autostart entry for Linux DEs without graphical-session.target ([#2637](https://github.com/AprilNEA/OpenLogi/pull/2637))
- *(camera)* expose anti-flicker and low light on windows and keep auto modes ([#2189](https://github.com/AprilNEA/OpenLogi/pull/2189))
- *(hid)* back off channel retirement for nodes that stay unanswered ([#2618](https://github.com/AprilNEA/OpenLogi/pull/2618))
- *(macos)* attribute sender-less button events ([#1442](https://github.com/AprilNEA/OpenLogi/pull/1442))
- *(device)* warn about a missing receiver uid once ([#2707](https://github.com/AprilNEA/OpenLogi/pull/2707))
- *(macos)* keep the zoom gesture out of software scroll inversion ([#2550](https://github.com/AprilNEA/OpenLogi/pull/2550))
- *(agent)* hold remapped mouse clicks for the length of the press ([#2334](https://github.com/AprilNEA/OpenLogi/pull/2334))
- *(gui)* let the arrow keys choose in the add device window ([#2690](https://github.com/AprilNEA/OpenLogi/pull/2690))
- *(windows)* keep momentum scrolling continuous during free spin ([#2616](https://github.com/AprilNEA/OpenLogi/pull/2616))
- *(assets)* match a g203 lightsync to its depot and read its markers ([#2562](https://github.com/AprilNEA/OpenLogi/pull/2562))
- *(agent)* verify wheel mode after an unanswered reconnect write ([#2596](https://github.com/AprilNEA/OpenLogi/pull/2596))
- *(linux)* launch an "Open application" target instead of xdg-opening it ([#839](https://github.com/AprilNEA/OpenLogi/pull/839))
- *(agent)* ignore a thumb-wheel touch that is not a roll ([#2109](https://github.com/AprilNEA/OpenLogi/pull/2109))
- *(overlay)* keep the backlight indicator out of Wayland tiling ([#2538](https://github.com/AprilNEA/OpenLogi/pull/2538))
- *(macos)* preserve Space shortcut arrow flags ([#2563](https://github.com/AprilNEA/OpenLogi/pull/2563))
- *(agent)* fire a thumb-wheel action once per flick ([#1905](https://github.com/AprilNEA/OpenLogi/pull/1905))
- *(device)* stabilize direct peripheral reconnect identity and support flat manifests ([#2341](https://github.com/AprilNEA/OpenLogi/pull/2341))
- *(inject)* give the macOS virtual keyboard its own vendor and product ID ([#2540](https://github.com/AprilNEA/OpenLogi/pull/2540))
- *(ui)* downscale device and icon assets with HiDPI Lanczos-3 RenderImage cache ([#2513](https://github.com/AprilNEA/OpenLogi/pull/2513))
- *(linux)* hand keyboard focus back from the gnome actions ring ([#2531](https://github.com/AprilNEA/OpenLogi/pull/2531))
- *(agent)* sustain smooth wheel-driven flick scrolling ([#2438](https://github.com/AprilNEA/OpenLogi/pull/2438))
- *(i18n)* translate Flow, gaming keyboard, and agent reconnect strings in Czech ([#2557](https://github.com/AprilNEA/OpenLogi/pull/2557))
- *(gui)* smooth scaled device artwork ([#2589](https://github.com/AprilNEA/OpenLogi/pull/2589))
- *(hid)* raise hotplug events only for Logitech nodes ([#2615](https://github.com/AprilNEA/OpenLogi/pull/2615))
- *(tray)* show a sidetone level between the steps ([#2641](https://github.com/AprilNEA/OpenLogi/pull/2641))
- *(overlay)* warm up the ring window at start ([#2645](https://github.com/AprilNEA/OpenLogi/pull/2645))
- *(device)* back off channel replacement while replacements keep failing ([#2643](https://github.com/AprilNEA/OpenLogi/pull/2643))
- *(overlay)* choose a ring slot as soon as the pointer leaves the centre circle ([#2655](https://github.com/AprilNEA/OpenLogi/pull/2655))
- *(gui)* keep the persisted product name while assets load ([#2658](https://github.com/AprilNEA/OpenLogi/pull/2658))
- *(agent-core)* name low-battery notices by the persisted product name ([#2659](https://github.com/AprilNEA/OpenLogi/pull/2659))
- *(overlay)* name the overlay windows in the task list ([#2660](https://github.com/AprilNEA/OpenLogi/pull/2660))
- *(i18n)* translate the German strings left in English ([#2668](https://github.com/AprilNEA/OpenLogi/pull/2668))
- *(inject)* send Linux media keys to the MPRIS player in use ([#2673](https://github.com/AprilNEA/OpenLogi/pull/2673))
- *(device)* land a restore owed to a channel inventory republishes ([#2679](https://github.com/AprilNEA/OpenLogi/pull/2679))
- *(agent-core)* count a Disable Keys write's device check against its deadline
- *(tray)* write a menu change only to the device the menu listed
- *(agent-core)* ask a keyboard to disable only the keys this version knows
- *(agent-core)* report a superseded Fn-lock write instead of reading the keyboard
- *(tray)* remember readings by device, not by receiver slot alone
- *(core)* record a device's route when saving its settings under its identity
- *(agent-core)* save no Fn lock a newer write superseded
- *(gui)* look again at a config revision whose file could not be read
- *(tray)* keep a menu change over a read that began before it
- *(agent-core)* report a DPI write a newer one superseded
- *(gui)* forget a dropped device's disable-keys snapshot with its card ([#2491](https://github.com/AprilNEA/OpenLogi/pull/2491))
- *(linux)* press kwin's ctrl+meta chord when the desktop-switch call fails ([#2488](https://github.com/AprilNEA/OpenLogi/pull/2488))
- *(linux)* switch workspaces with cosmic's super+ctrl chord ([#2486](https://github.com/AprilNEA/OpenLogi/pull/2486))
- *(hid)* recognise the g613's lightspeed receiver 046d:c53d ([#2485](https://github.com/AprilNEA/OpenLogi/pull/2485))
- *(gui)* decode a keyboard render by its bytes for the computed glow ([#2467](https://github.com/AprilNEA/OpenLogi/pull/2467))
- *(linux)* run the nix package tests in the dev profile ([#2462](https://github.com/AprilNEA/OpenLogi/pull/2462))
- *(gui)* read webp render sizes for the side and main views ([#2463](https://github.com/AprilNEA/OpenLogi/pull/2463))
- *(overlay)* edge the notice card with a hairline
- *(overlay)* keep the charge visible on a low-battery notice
- *(gui)* ring the selected lighting swatch outside its colour
- *(gui)* mark the active device in the home gallery and list
- *(gui)* truncate detail rail labels with a tooltip
- *(gui)* drop the on/off word from toggles
- *(gui)* mark the chosen segment in every button group
- *(device)* look up litra route locks under a std mutex ([#2447](https://github.com/AprilNEA/OpenLogi/pull/2447))
- *(device)* give a slow unifying device's first-sight walk time to finish ([#2445](https://github.com/AprilNEA/OpenLogi/pull/2445))
- *(inject)* post the phased thumb-wheel gesture as pixels on macos ([#2440](https://github.com/AprilNEA/OpenLogi/pull/2440))
- *(agent)* scroll a push right after a momentum catch instead of swallowing it ([#2437](https://github.com/AprilNEA/OpenLogi/pull/2437))
- *(device)* settle a direct hid++ 1.0 answer instead of retiring its channel ([#2433](https://github.com/AprilNEA/OpenLogi/pull/2433))
- *(hid)* recognise the mx revolution's nano receiver 046d:c51a ([#2431](https://github.com/AprilNEA/OpenLogi/pull/2431))
- *(agent)* announce dpi button writes so the gui re-reads the dpi ([#2427](https://github.com/AprilNEA/OpenLogi/pull/2427))
- *(flow)* name the clippy lints the generated proto code needs ([#2424](https://github.com/AprilNEA/OpenLogi/pull/2424))
- *(hidpp)* decode chunked device names as a whole ([#2184](https://github.com/AprilNEA/OpenLogi/pull/2184))
- *(inject)* leave modifiers already down out of windows held chords ([#2418](https://github.com/AprilNEA/OpenLogi/pull/2418))
- *(inject)* leave modifiers already down out of tapped chords ([#2416](https://github.com/AprilNEA/OpenLogi/pull/2416))
- *(gui)* select the g512 render and key metadata in the g513 depot ([#2405](https://github.com/AprilNEA/OpenLogi/pull/2405))
- *(cli)* say the input monitoring note only on macos ([#2406](https://github.com/AprilNEA/OpenLogi/pull/2406))
- *(gui)* name a g512 that shares the g513 asset depot ([#2403](https://github.com/AprilNEA/OpenLogi/pull/2403))
- *(device)* treat a dpi read rejected with invalid argument as unsupported ([#2391](https://github.com/AprilNEA/OpenLogi/pull/2391))
- *(gui)* keep scrollbars drawn when the platform asks for them ([#2389](https://github.com/AprilNEA/OpenLogi/pull/2389))
- *(agent)* keep another mouse's click native once the selected one diverts it ([#2387](https://github.com/AprilNEA/OpenLogi/pull/2387))
- *(inject)* post wheel events as zooms while the macOS zoom modifier is held ([#2385](https://github.com/AprilNEA/OpenLogi/pull/2385))
- *(device)* resend 0x8081 requests a keyboard answers busy ([#2382](https://github.com/AprilNEA/OpenLogi/pull/2382))
- *(hid)* keep the linux kernel's hid++ software id out of the lease pool ([#2380](https://github.com/AprilNEA/OpenLogi/pull/2380))
- *(gui)* draw the base model for a colour variant whose renders are not images ([#2379](https://github.com/AprilNEA/OpenLogi/pull/2379))
- *(core)* match the pink g502 lightspeed to its gaming layout ([#2378](https://github.com/AprilNEA/OpenLogi/pull/2378))
- *(fixture,hid)* drop unsolicited hid++ input from cassette captures ([#2377](https://github.com/AprilNEA/OpenLogi/pull/2377))
- *(core)* match the purple g502 lightspeed to its gaming layout ([#2373](https://github.com/AprilNEA/OpenLogi/pull/2373))
- *(permissions)* skip event nodes udev does not classify as a mouse ([#2368](https://github.com/AprilNEA/OpenLogi/pull/2368))
- *(inject)* post windows modifiers and fixed keys with their scan code ([#2350](https://github.com/AprilNEA/OpenLogi/pull/2350))
- *(device)* switch hosts when a diverted Easy-Switch key is released ([#2355](https://github.com/AprilNEA/OpenLogi/pull/2355))
- *(gui)* consume the settings view on the macOS permissions page ([#2354](https://github.com/AprilNEA/OpenLogi/pull/2354))
- *(device)* hear host keys from the moment they are armed ([#2348](https://github.com/AprilNEA/OpenLogi/pull/2348))
- *(gui)* stack the Ring size segment under its caption
- *(gui)* match the mouse profile radios to their setting's text size
- *(gui)* size theme cards to the Appearance page width
- *(gui)* make Done the primary action after pairing
- *(gui)* keep Tab working after a pairing step replaces the clicked control
- *(gui)* fit the Actions Ring page at larger scales and narrow widths
- *(gui)* give the device name the header's free width
- *(gui)* drop the Studio Light card title that repeats the tab name
- *(gui)* let device tabs shrink beside the rail at narrow widths
- *(gui)* lay out the camera controls with SliderRow
- *(gui)* set the Settings sensitivity rows in the kit items' type step
- *(gui)* lay out the press-force row with SliderRow
- *(gui)* let a mouse label value wrap to three lines
- *(gui)* keep every key name whole in the keys inspector
- *(gui)* close Add Device and mark devices reconnecting while the agent is lost
- *(gui)* give low-contrast theme accents a visible fallback
- *(gui)* name every window before its first wayland commit ([#2344](https://github.com/AprilNEA/OpenLogi/pull/2344))
- *(gui)* name OpenLogi Agent in the Input Monitoring row while it is denied ([#2113](https://github.com/AprilNEA/OpenLogi/pull/2113))
- *(inject)* keep quotes in windows run command ([#2337](https://github.com/AprilNEA/OpenLogi/pull/2337))
- *(overlay)* let go of the display on windows while nothing shows ([#2339](https://github.com/AprilNEA/OpenLogi/pull/2339))
- *(device)* report a 0x1000 battery without mileage as a level ([#2333](https://github.com/AprilNEA/OpenLogi/pull/2333))

## [0.9.0] - 2026-11-03

### Added

- *(overlay)* float translucent actions ring slots with tailed labels
- *(gui,overlay)* choose the actions ring size per device
- *(overlay)* aim actions ring slots by direction
- *(agent,ipc)* choose an actions ring slot on releasing a held trigger
- *(core)* map a pointer direction to its actions ring slot
- *(overlay)* float the actions ring slots without a backing disc

### Fixed

- *(gui)* read DPI only from a device with adjustable DPI ([#2321](https://github.com/AprilNEA/OpenLogi/pull/2321))
- *(gui)* show scrollbars on the key binding and flow inspector lists ([#2316](https://github.com/AprilNEA/OpenLogi/pull/2316))
- *(gui)* show the cancel glyph in the actions ring preview
- *(gui)* show a scrollbar on the pairing window's step content ([#2319](https://github.com/AprilNEA/OpenLogi/pull/2319))
- *(gui)* read each diagnostics row from its own device record ([#2317](https://github.com/AprilNEA/OpenLogi/pull/2317))
- *(flow)* keep idle QUIC connections alive
- *(camera)* make reset to defaults and profiles stick on macOS ([#2314](https://github.com/AprilNEA/OpenLogi/pull/2314))
- *(device)* name offline Unifying slots from the receiver ([#2310](https://github.com/AprilNEA/OpenLogi/pull/2310))
- *(inject)* log failed scripts and stop waiting on a backgrounded child ([#2301](https://github.com/AprilNEA/OpenLogi/pull/2301))
- *(hook)* withdraw a macos watchdog exit the tap thread outran ([#2302](https://github.com/AprilNEA/OpenLogi/pull/2302))
- *(inject)* release each typed character and clear its modifiers ([#2300](https://github.com/AprilNEA/OpenLogi/pull/2300))
- *(agent)* check before re-adding the windows tray icon ([#2297](https://github.com/AprilNEA/OpenLogi/pull/2297))
- *(hook)* replay windows wheel impulses in the system scrolling direction ([#2292](https://github.com/AprilNEA/OpenLogi/pull/2292))
- *(gui)* give error captions a red that meets text contrast
- *(gui)* bind window and edit shortcuts to Ctrl outside macOS
- *(gui)* close Add Device and update consent with Escape
- *(gui)* name and enlarge icon-only buttons
- *(gui)* give bespoke controls one keyboard focus ring
- *(hid)* route windows vendor reports to the collection that declares them ([#2283](https://github.com/AprilNEA/OpenLogi/pull/2283))

## [0.8.21-beta.58] - 2026-11-02

### Added

- *(flow)* pair computers from the Flow window ([#2268](https://github.com/AprilNEA/OpenLogi/pull/2268))
- *(gui,agent)* add headset sidetone control for the G535 ([#2146](https://github.com/AprilNEA/OpenLogi/pull/2146))
- *(gui)* add the Flow window and its header button ([#2261](https://github.com/AprilNEA/OpenLogi/pull/2261))
- *(agent)* integrate Flow handoff orchestration ([#1104](https://github.com/AprilNEA/OpenLogi/pull/1104))
- *(agent)* add Flow edge detection ([#1103](https://github.com/AprilNEA/OpenLogi/pull/1103))
- *(hid)* add host switching IPC and diagnostic CLI ([#1102](https://github.com/AprilNEA/OpenLogi/pull/1102))
- *(core)* add Flow configuration ([#1101](https://github.com/AprilNEA/OpenLogi/pull/1101))
- *(flow)* add protocol, transport, discovery, and sessions ([#1100](https://github.com/AprilNEA/OpenLogi/pull/1100))
- *(hid)* recognise Spotlight receiver 046d:c53e ([#2157](https://github.com/AprilNEA/OpenLogi/pull/2157))
- *(agent)* add per-device momentum scrolling ([#1994](https://github.com/AprilNEA/OpenLogi/pull/1994))

### Changed

- *(gui)* embed the 512 px logo instead of the 1024 px master

### Fixed

- *(gui)* stop drawing the unifying logo for nano and lightspeed receivers ([#2141](https://github.com/AprilNEA/OpenLogi/pull/2141))
- *(gui)* name actions ring preview slots by their custom label ([#2266](https://github.com/AprilNEA/OpenLogi/pull/2266))
- *(cli)* report hid++ 1.0 devices in diag features instead of dumping them ([#2253](https://github.com/AprilNEA/OpenLogi/pull/2253))
- *(i18n)* use Standardfunktion for the German native function label ([#2180](https://github.com/AprilNEA/OpenLogi/pull/2180))
- *(gui)* keep the keyboard still and name every key beside it
- *(gui)* read an unbound keyboard key as its native function
- *(gui)* lift dark text so the highlighted Select row stays readable
- *(gui)* stop a hovered Home view mode looking selected
- *(gui)* mark the selected theme filter like the cards beside it
- *(gui)* fill the chosen segment of a button group with the accent
- *(gui)* give the selected fill and dark slider thumb visible tokens
- *(gui)* name the keyboard lighting switch by what it does
- *(i18n)* use sentence case for settings labels and shorten the profile note
- *(gui)* wrap the Linux device-access hint and link its fix guide
- *(gui)* fit mouse hotspot labels and render to the canvas area
- *(gui)* keep the shell and offer retry while the agent is unreachable
- *(gui)* make the add device steps read as a guided flow
- *(gui)* stop repeating the actions ring name on its page
- *(gui)* keep the ring's custom shortcut field in view
- *(gui)* use the house switch for the actions ring toggles
- *(gui)* lay out every slider setting with one slider row
- *(gui)* drop the Lighting card title that repeats the tab name
- *(gui)* keep battery readouts one width as the charge changes
- *(gui)* label the Manage this device switch On/Off
- *(gui)* set Device tab label/value rows on one baseline
- *(gui)* open each device tab at its top
- *(gui)* fade carousel cards cut by the row edge
- *(gui)* give every home grid row the same column width
- *(gui)* color the transport glyph in home list rows
- *(hook)* debounce linux mouse buttons the way libinput does ([#2247](https://github.com/AprilNEA/OpenLogi/pull/2247))
- *(hook)* debounce linux wheel jitter on the pass-through device ([#2243](https://github.com/AprilNEA/OpenLogi/pull/2243))
- *(agent)* stop mapping native horizontal scroll to thumb-wheel bindings ([#2245](https://github.com/AprilNEA/OpenLogi/pull/2245))
- *(ci)* reclaim root-owned Crowdin downloads before merging catalogs ([#2236](https://github.com/AprilNEA/OpenLogi/pull/2236))
- *(cli)* say disabled in the windows hid-only note ([#2224](https://github.com/AprilNEA/OpenLogi/pull/2224))
- *(macos)* flag a shortcut's arrow key with fn as a keyboard does ([#2218](https://github.com/AprilNEA/OpenLogi/pull/2218))
- *(device)* restore the 0x8110 button mapping when leaving host mode ([#2222](https://github.com/AprilNEA/OpenLogi/pull/2222))
- *(cli)* name logitech devices that expose no hid++ interface ([#2220](https://github.com/AprilNEA/OpenLogi/pull/2220))
- *(gui)* focus existing settings window during action dispatch
- *(agent)* run pointer-mode shortcuts the focused app binds the same way ([#2216](https://github.com/AprilNEA/OpenLogi/pull/2216))

## [0.8.20] - 2026-11-01

### Added

- *(camera)* pick the preview's resolution and frame rate on all platforms ([#2185](https://github.com/AprilNEA/OpenLogi/pull/2185))
- *(device)* support the MX Creative Keypad's LCD keys and binding pages ([#1873](https://github.com/AprilNEA/OpenLogi/pull/1873))
- *(cli)* add diag mouse-buttons to read 0x8110 slots ([#2179](https://github.com/AprilNEA/OpenLogi/pull/2179))
- *(device)* add G502 LIGHTSPEED support ([#1729](https://github.com/AprilNEA/OpenLogi/pull/1729))
- *(device)* identify HID++ 1.0 devices behind a Unifying receiver ([#1750](https://github.com/AprilNEA/OpenLogi/pull/1750))

### Changed

- *(agent)* log hook-captured actions from the workers, not the tap callback ([#2116](https://github.com/AprilNEA/OpenLogi/pull/2116))

### Fixed

- *(desktop)* show only host-side tabs for a hid++ 1.0 device ([#2209](https://github.com/AprilNEA/OpenLogi/pull/2209))
- *(device)* keep the linux kernel's m650 side-button diversion on teardown ([#2164](https://github.com/AprilNEA/OpenLogi/pull/2164))
- *(desktop)* place callouts where their controls are so leaders never cross ([#2145](https://github.com/AprilNEA/OpenLogi/pull/2145))
- *(macos)* press shortcut modifiers as keys on the CGEvent fallback ([#2205](https://github.com/AprilNEA/OpenLogi/pull/2205))
- *(device)* skip a refused root row in the feature dump ([#2206](https://github.com/AprilNEA/OpenLogi/pull/2206))
- *(hidpp)* decode unifying device kinds with the hid++ 1.0 type table ([#2203](https://github.com/AprilNEA/OpenLogi/pull/2203))
- *(device)* keep a direct channel that answers its refresh ping ([#2193](https://github.com/AprilNEA/OpenLogi/pull/2193))
- *(desktop)* refuse shift with a symbol key when recording a shortcut ([#2181](https://github.com/AprilNEA/OpenLogi/pull/2181))
- *(windows)* offer to launch openlogi when the msi finishes ([#2176](https://github.com/AprilNEA/OpenLogi/pull/2176))
- *(gui)* name Karabiner-Elements in the stalled Input Monitoring note ([#2175](https://github.com/AprilNEA/OpenLogi/pull/2175))
- *(gui)* fit new windows to the display work area ([#2172](https://github.com/AprilNEA/OpenLogi/pull/2172))
- *(hid)* name Karabiner-Elements when a granted device open fails ([#2173](https://github.com/AprilNEA/OpenLogi/pull/2173))
- *(device)* deliver the click of a gesture source without raw xy ([#2168](https://github.com/AprilNEA/OpenLogi/pull/2168))
- *(gui)* name nano and lightspeed receivers by their own family ([#1228](https://github.com/AprilNEA/OpenLogi/pull/1228))
- *(device,agent)* drop the linux kernel's echo of a diverted button ([#2160](https://github.com/AprilNEA/OpenLogi/pull/2160))
- *(windows)* mark extended virtual keys with KEYEVENTF_EXTENDEDKEY ([#1958](https://github.com/AprilNEA/OpenLogi/pull/1958))
- *(overlay)* keep the macos actions ring from taking key focus ([#2152](https://github.com/AprilNEA/OpenLogi/pull/2152))

## [0.8.19] - 2026-10-29

### Added

- *(desktop)* record a custom shortcut from a key press ([#2138](https://github.com/AprilNEA/OpenLogi/pull/2138))
- *(core)* accept Print Screen in shortcuts ([#2128](https://github.com/AprilNEA/OpenLogi/pull/2128))
- *(gui)* offer run shell command in the mouse button picker ([#2124](https://github.com/AprilNEA/OpenLogi/pull/2124))
- *(gui)* offer open application or folder in the keyboard key panel ([#2103](https://github.com/AprilNEA/OpenLogi/pull/2103))
- *(core)* accept Insert and keycap abbreviations in shortcuts ([#2087](https://github.com/AprilNEA/OpenLogi/pull/2087))

### Changed

- *(agent)* block the button worker until a command or long-press deadline ([#2094](https://github.com/AprilNEA/OpenLogi/pull/2094))
- *(hook)* read the power epoch only while a callback is entered ([#2097](https://github.com/AprilNEA/OpenLogi/pull/2097))

### Fixed

- *(inject)* switch spaces on a mirrored display set ([#2148](https://github.com/AprilNEA/OpenLogi/pull/2148))
- *(device,agent)* change the diverted keyboard keys in place on app switch ([#2144](https://github.com/AprilNEA/OpenLogi/pull/2144))
- *(device,agent)* let capture report a dead channel to inventory ([#2112](https://github.com/AprilNEA/OpenLogi/pull/2112))
- *(i18n)* translate the German leftovers and fix the Scroll Lock toast ([#2111](https://github.com/AprilNEA/OpenLogi/pull/2111))
- *(desktop)* size the device details labels in rem like the configuration card ([#2114](https://github.com/AprilNEA/OpenLogi/pull/2114))
- *(overlay)* run the overlay without AccessKit so closed windows are freed ([#2115](https://github.com/AprilNEA/OpenLogi/pull/2115))
- *(gui)* ignore a stale asset origin when placing mouse hotspots ([#1577](https://github.com/AprilNEA/OpenLogi/pull/1577))
- *(windows)* suppress console flash from RunShellCommand ([#1361](https://github.com/AprilNEA/OpenLogi/pull/1361))
- *(gui)* read the camera controls off the UI thread ([#2104](https://github.com/AprilNEA/OpenLogi/pull/2104))
- *(agent)* re-arm capture after a session task panics ([#1902](https://github.com/AprilNEA/OpenLogi/pull/1902))
- *(cli)* request Input Monitoring before direct fixture capture ([#2084](https://github.com/AprilNEA/OpenLogi/pull/2084))
- *(gui)* restore native keyboard controls when clearing bindings ([#2036](https://github.com/AprilNEA/OpenLogi/pull/2036))
- *(gui)* size the camera preview with the interface scale ([#2058](https://github.com/AprilNEA/OpenLogi/pull/2058))
- *(agent)* apply the macOS menu-bar toggle without a restart ([#2099](https://github.com/AprilNEA/OpenLogi/pull/2099))
- *(linux)* require read/write access to /dev/uinput in the input access probe ([#2098](https://github.com/AprilNEA/OpenLogi/pull/2098))
- *(hook)* follow WM_CLASS rewrites on the focused X11 window ([#2080](https://github.com/AprilNEA/OpenLogi/pull/2080))
- *(desktop)* replace a sub-floor smartshift threshold before saving it ([#2081](https://github.com/AprilNEA/OpenLogi/pull/2081))
- *(linux)* stabilize actions ring placement during gnome animations ([#2037](https://github.com/AprilNEA/OpenLogi/pull/2037))
- *(linux)* retry Hyprland desktop switches with the Lua dispatcher ([#2059](https://github.com/AprilNEA/OpenLogi/pull/2059))
- *(cli)* read 0x1001 battery voltage in diag battery ([#2049](https://github.com/AprilNEA/OpenLogi/pull/2049))
- *(macos)* keep held modifiers on re-posted media keys ([#2056](https://github.com/AprilNEA/OpenLogi/pull/2056))
- *(agent)* keep the macOS relaunch successor out of the agent's process group ([#2063](https://github.com/AprilNEA/OpenLogi/pull/2063))
- *(agent)* recover mouse capture across Bluetooth and Bolt switches ([#1746](https://github.com/AprilNEA/OpenLogi/pull/1746))
- *(overlay)* keep the Windows Actions Ring from taking the foreground ([#2053](https://github.com/AprilNEA/OpenLogi/pull/2053))
- *(desktop)* mark the selected pill with the accent border ([#2047](https://github.com/AprilNEA/OpenLogi/pull/2047))

## [0.8.18] - 2026-10-25

### Added

- *(assets)* ask the jsDelivr data API for the newest asset release ([#2040](https://github.com/AprilNEA/OpenLogi/pull/2040))
- *(desktop)* add a keyboard backlight duration timer ([#1879](https://github.com/AprilNEA/OpenLogi/pull/1879))
- *(core,agent,gui)* add guarded disable-keys controls ([#993](https://github.com/AprilNEA/OpenLogi/pull/993))
- *(core,agent,gui)* add a press force setting for the MX Master 4 Haptic Sense Panel ([#2021](https://github.com/AprilNEA/OpenLogi/pull/2021))
- *(hidpp)* add capability-bound force sensing buttons ([#2016](https://github.com/AprilNEA/OpenLogi/pull/2016))
- *(release)* cut betas from a workflow and tell the tap about them ([#2005](https://github.com/AprilNEA/OpenLogi/pull/2005))
- *(release)* build a beta at its own version ([#2004](https://github.com/AprilNEA/OpenLogi/pull/2004))
- *(xtask,ci)* compose update channel files from per-release records ([#2000](https://github.com/AprilNEA/OpenLogi/pull/2000))
- *(agent)* drive the mock agent from a stdin control console ([#2003](https://github.com/AprilNEA/OpenLogi/pull/2003))

### Fixed

- *(assets)* follow the 0.1 asset release line instead of pinning 0.1.0 ([#2039](https://github.com/AprilNEA/OpenLogi/pull/2039))
- *(i18n)* translate the receiver chooser, old-pairing cleanup, and update channel in Czech ([#2034](https://github.com/AprilNEA/OpenLogi/pull/2034))
- *(cli)* route backlight operations through the agent ([#2031](https://github.com/AprilNEA/OpenLogi/pull/2031))
- *(windows)* post the layout's scan code with keys a layout can move ([#2028](https://github.com/AprilNEA/OpenLogi/pull/2028))
- *(overlay)* draw the Windows Actions Ring without a window frame ([#1913](https://github.com/AprilNEA/OpenLogi/pull/1913))
- *(agent)* re-apply volatile settings after replacing a dead channel ([#1997](https://github.com/AprilNEA/OpenLogi/pull/1997))
- *(i18n)* translate the disable-keys strings in 22 locales ([#2024](https://github.com/AprilNEA/OpenLogi/pull/2024))
- *(deps)* update Tokio for AsyncFd soundness advisory ([#2019](https://github.com/AprilNEA/OpenLogi/pull/2019))
- *(device)* bound Bolt receiver identity reads ([#2009](https://github.com/AprilNEA/OpenLogi/pull/2009))
- *(release)* name Sparkle deltas so Sparkle applies them ([#2002](https://github.com/AprilNEA/OpenLogi/pull/2002))

## [0.8.17] - 2026-10-22

### Added

- *(agent)* report whether the virtual HID keyboard carries keys ([#1991](https://github.com/AprilNEA/OpenLogi/pull/1991))
- *(device)* recognize the Logitech G600 as a standalone mouse ([#1961](https://github.com/AprilNEA/OpenLogi/pull/1961))
- *(desktop)* let users follow the beta update channel ([#1980](https://github.com/AprilNEA/OpenLogi/pull/1980))
- *(xtask)* read the release channel and build version from the tag ([#1978](https://github.com/AprilNEA/OpenLogi/pull/1978))

### Fixed

- *(gui)* preserve long-press actions when editing a button action ([#1876](https://github.com/AprilNEA/OpenLogi/pull/1876))
- *(hid)* keep long-only HID++ collections long-only on Windows ([#1983](https://github.com/AprilNEA/OpenLogi/pull/1983))
- *(device)* stop a cached probe from hiding a dead direct channel ([#1979](https://github.com/AprilNEA/OpenLogi/pull/1979))
- *(hook)* log both windows when the pointer gate rejects a keyboard action ([#1966](https://github.com/AprilNEA/OpenLogi/pull/1966))
- *(release)* load only the Codex fields 1Password holds and surface why notes fall back ([#1987](https://github.com/AprilNEA/OpenLogi/pull/1987))
- *(macos)* switch Spaces through the user's shortcut so the Dock slides ([#1847](https://github.com/AprilNEA/OpenLogi/pull/1847))
- *(macos)* carry integer wheel ticks on synthetic line scroll events ([#1969](https://github.com/AprilNEA/OpenLogi/pull/1969))
- *(hid)* read whole Bolt slot names, from 0x0005 or both codename chunks ([#1962](https://github.com/AprilNEA/OpenLogi/pull/1962))
- *(linux)* stop counting our own pass-through mouse in the input access probe ([#1971](https://github.com/AprilNEA/OpenLogi/pull/1971))

## [0.8.16] - 2026-10-21

### Highlights

- **macOS: shortcut keys go through a virtual HID keyboard.** When a button
  sends a keyboard shortcut, the signed OpenLogi Agent presses the keys on a
  virtual keyboard named "OpenLogi Virtual Keyboard". macOS handles them as keys
  from a USB keyboard. This targets shortcuts that work from a real keyboard but
  did not work from OpenLogi ([#1653](https://github.com/AprilNEA/OpenLogi/issues/1653),
  [#744](https://github.com/AprilNEA/OpenLogi/issues/744)). Apple granted
  OpenLogi the restricted HID virtual-device entitlement for this
  ([#1918](https://github.com/AprilNEA/OpenLogi/pull/1918),
  [#1929](https://github.com/AprilNEA/OpenLogi/pull/1929)). No new permission is
  needed. Builds from source, and a system that does not let the agent create
  the device, type keys as before.

### Added

- *(pointer)* light the DPI LED in precision mode ([#1934](https://github.com/AprilNEA/OpenLogi/pull/1934))
- *(pointer)* precision mode on mice with adjustable DPI ([#1932](https://github.com/AprilNEA/OpenLogi/pull/1932))
- *(release)* ship Sparkle delta updates ([#1925](https://github.com/AprilNEA/OpenLogi/pull/1925))
- *(core,agent,gui)* pointer speed and precision mode for 0x2205 mice ([#1922](https://github.com/AprilNEA/OpenLogi/pull/1922))
- *(xtask,ci)* sign the macOS agent with its HID virtual-device profile ([#1929](https://github.com/AprilNEA/OpenLogi/pull/1929))
- *(macos,gui)* say when Secure Input pauses key remapping ([#1926](https://github.com/AprilNEA/OpenLogi/pull/1926))
- *(inject,gui)* slide desktop switches like a three-finger swipe ([#1921](https://github.com/AprilNEA/OpenLogi/pull/1921))
- *(inject)* type synthesized macOS keys through a virtual HID keyboard ([#1918](https://github.com/AprilNEA/OpenLogi/pull/1918))

### Fixed

- *(hidpp)* publish the 0x8071 nv-effect sync event as raw bytes ([#1951](https://github.com/AprilNEA/OpenLogi/pull/1951))
- *(core,device,agent,gui)* choose the receiver before pairing a device ([#1614](https://github.com/AprilNEA/OpenLogi/pull/1614))
- *(hidpp,device)* read the 0x2201 default DPI only from feature version 1 ([#1952](https://github.com/AprilNEA/OpenLogi/pull/1952))
- *(device)* read the 0x1000 battery capability before mapping levels ([#1938](https://github.com/AprilNEA/OpenLogi/pull/1938))
- *(hidpp,device)* publish 0x1b04 reporting changes made by other clients ([#1946](https://github.com/AprilNEA/OpenLogi/pull/1946))
- *(hidpp)* decode unified battery status bytes 3-5 by feature version ([#1941](https://github.com/AprilNEA/OpenLogi/pull/1941))
- *(device)* drop short 0x2121 movements and re-read SmartShift on a ratchet switch ([#1944](https://github.com/AprilNEA/OpenLogi/pull/1944))
- *(agent)* hand the haptic enable back after Actions Ring sessions ([#1942](https://github.com/AprilNEA/OpenLogi/pull/1942))
- *(hidpp,device)* reconcile DPI after a sensor calibration broadcast ([#1947](https://github.com/AprilNEA/OpenLogi/pull/1947))
- *(gui)* save a DPI only after the device confirms it ([#1943](https://github.com/AprilNEA/OpenLogi/pull/1943))
- *(hidpp,device,cli)* keep getFwInfo transport bytes 9-15 raw ([#1945](https://github.com/AprilNEA/OpenLogi/pull/1945))
- *(hidpp,device)* re-read settings on a 0x4521 disabled-key report ([#1940](https://github.com/AprilNEA/OpenLogi/pull/1940))
- *(hidpp)* bound 0x2111 torque and refuse a short capabilities reply ([#1939](https://github.com/AprilNEA/OpenLogi/pull/1939))
- *(hidpp)* gate the illumination effective maximum in its wrapper ([#1937](https://github.com/AprilNEA/OpenLogi/pull/1937))
- *(hidpp,device)* write all 0x8070 zones safely and gate v1 functions ([#1936](https://github.com/AprilNEA/OpenLogi/pull/1936))
- *(device)* restore thumb-wheel reporting as found and harden its capture ([#1935](https://github.com/AprilNEA/OpenLogi/pull/1935))
- *(hidpp)* keep unmodelled backlight option bits on write ([#1933](https://github.com/AprilNEA/OpenLogi/pull/1933))
- *(desktop)* show Pointer tab for mice and trackballs with software scroll inversion ([#1880](https://github.com/AprilNEA/OpenLogi/pull/1880))
- *(device,agent)* move linked devices after a keyboard that switches by itself ([#1920](https://github.com/AprilNEA/OpenLogi/pull/1920))
- *(deps)* bump rustls-webpki and webpki roots for emSign advisories ([#1924](https://github.com/AprilNEA/OpenLogi/pull/1924))
- *(agent)* relaunch when Input Monitoring is granted after launch ([#1919](https://github.com/AprilNEA/OpenLogi/pull/1919))

## [0.8.15] - 2026-10-20

### Added

- *(core,gui)* share per-app profiles across platforms with [apps] aliases ([#1907](https://github.com/AprilNEA/OpenLogi/pull/1907))
- *(overlay)* show an indicator when a keyboard turns a lock key on or off ([#1898](https://github.com/AprilNEA/OpenLogi/pull/1898))
- *(overlay)* show a notice when a device's battery runs low ([#1891](https://github.com/AprilNEA/OpenLogi/pull/1891))
- *(linux)* ship a Flatpak bundle with each release ([#767](https://github.com/AprilNEA/OpenLogi/pull/767))
- *(hidpp)* add scrolling force control for smartshift enhanced mice ([#1636](https://github.com/AprilNEA/OpenLogi/pull/1636))
- *(core,gui)* allow middle click gesture mode ([#1738](https://github.com/AprilNEA/OpenLogi/pull/1738))
- *(overlay)* show keyboard backlight level ([#1695](https://github.com/AprilNEA/OpenLogi/pull/1695))
- *(linux)* support Hyprland native remaps ([#1152](https://github.com/AprilNEA/OpenLogi/pull/1152))
- *(linux)* route window-manager native actions through KWin D-Bus on KDE ([#1087](https://github.com/AprilNEA/OpenLogi/pull/1087))
- *(gui)* show the receiver slot on each device card ([#1802](https://github.com/AprilNEA/OpenLogi/pull/1802))
- *(desktop)* save a change made on a Litra as its setting ([#1870](https://github.com/AprilNEA/OpenLogi/pull/1870))
- *(gui)* add Power User actions to the Action Ring editor ([#1445](https://github.com/AprilNEA/OpenLogi/pull/1445))
- *(gui)* add a Reset to defaults button to the F-key binding panel ([#1255](https://github.com/AprilNEA/OpenLogi/pull/1255))
- *(gui)* add device default option for keyboard bindings ([#702](https://github.com/AprilNEA/OpenLogi/pull/702))
- *(agent)* keep a change made on a Litra as its setting and publish it ([#1866](https://github.com/AprilNEA/OpenLogi/pull/1866))
- *(gui)* add a Next / Previous Desktop thumb-wheel preset ([#1848](https://github.com/AprilNEA/OpenLogi/pull/1848))
- *(device)* reach Litra lights over HID++ 0x1990 with read-back ([#1841](https://github.com/AprilNEA/OpenLogi/pull/1841))
- *(desktop)* add a per-device smooth wheel switch to the Scrolling card ([#1839](https://github.com/AprilNEA/OpenLogi/pull/1839))
- *(device)* smooth a mouse's main wheel by diverting it (0x2121) ([#1837](https://github.com/AprilNEA/OpenLogi/pull/1837))
- *(desktop)* offer hold-to-scroll-sideways for Back and Forward ([#1835](https://github.com/AprilNEA/OpenLogi/pull/1835))
- *(device)* hold Back or Forward to scroll sideways with the main wheel (0x1b04 raw wheel) ([#1828](https://github.com/AprilNEA/OpenLogi/pull/1828))

### Fixed

- *(overlay)* draw one Actions Ring per display on Wayland ([#1906](https://github.com/AprilNEA/OpenLogi/pull/1906))
- *(device)* drop a lock-state read that answers after a reconnection ([#1899](https://github.com/AprilNEA/OpenLogi/pull/1899))
- *(core,agent)* chain swipes within one gesture-button hold ([#1652](https://github.com/AprilNEA/OpenLogi/pull/1652))
- *(agent)* include MiddleClick in the macOS HID++ gesture ownership ([#1380](https://github.com/AprilNEA/OpenLogi/pull/1380))
- *(macos)* preserve fractional wheel distance ([#1154](https://github.com/AprilNEA/OpenLogi/pull/1154))
- *(i18n)* route hardcoded GUI labels through the catalog ([#1331](https://github.com/AprilNEA/OpenLogi/pull/1331))
- *(hid)* capture the M720 Triathlon's multiplatform gesture button ([#1613](https://github.com/AprilNEA/OpenLogi/pull/1613))
- *(gui)* fold leftover receiver pairings into one device card ([#1801](https://github.com/AprilNEA/OpenLogi/pull/1801))
- *(gui)* allow clearing function-key bindings ([#962](https://github.com/AprilNEA/OpenLogi/pull/962))
- *(hid)* suppress duplicate Bolt pairing slots ([#963](https://github.com/AprilNEA/OpenLogi/pull/963))
- *(hook)* fall back to a recent device attribution on macOS ([#805](https://github.com/AprilNEA/OpenLogi/pull/805))
- *(linux)* grab a mouse again after it reconnects or appears late ([#1869](https://github.com/AprilNEA/OpenLogi/pull/1869))
- *(linux)* keep "pen" out of the uinput device names ([#1868](https://github.com/AprilNEA/OpenLogi/pull/1868))
- *(inject)* give the Windows Screenshot action its own Win+PrtScn chord ([#1867](https://github.com/AprilNEA/OpenLogi/pull/1867))
- *(hid)* open HID++ channels concurrently, not one node at a time ([#1443](https://github.com/AprilNEA/OpenLogi/pull/1443))
- *(gui)* enlarge About panel logo ([#1364](https://github.com/AprilNEA/OpenLogi/pull/1364))
- *(gui)* embed the Sleep action's moon glyph ([#790](https://github.com/AprilNEA/OpenLogi/pull/790))
- *(linux)* report input access as denied when the event node is unreadable ([#787](https://github.com/AprilNEA/OpenLogi/pull/787))
- *(agent)* write a light only when a reload changes its settings ([#1865](https://github.com/AprilNEA/OpenLogi/pull/1865))
- *(i18n)* translate the hold-modifiers and tap-key actions in Czech ([#1850](https://github.com/AprilNEA/OpenLogi/pull/1850))
- *(agent)* log thumb-wheel continuous-scroll dispatch ([#1852](https://github.com/AprilNEA/OpenLogi/pull/1852))
- *(gui)* recognize the MX Ergo precision-mode button slot ([#1855](https://github.com/AprilNEA/OpenLogi/pull/1855))
- *(cli)* drop a paired device with no identity from fixture capture ([#1861](https://github.com/AprilNEA/OpenLogi/pull/1861))
- *(gui)* retain observed connection icons for offline devices ([#1830](https://github.com/AprilNEA/OpenLogi/pull/1830))
- *(gui)* show the Actions Ring tab for keyboards with a Keys panel ([#1844](https://github.com/AprilNEA/OpenLogi/pull/1844))

## [0.8.14] - 2026-10-15

### Added

- *(desktop)* show Easy-Switch hosts on the Device tab and rename them ([#1825](https://github.com/AprilNEA/OpenLogi/pull/1825))
- *(device)* read Easy-Switch host names and OS, and rename hosts (0x1815) ([#1824](https://github.com/AprilNEA/OpenLogi/pull/1824))
- *(desktop)* control the keyboard backlight from the Device tab ([#1812](https://github.com/AprilNEA/OpenLogi/pull/1812))
- *(device)* set keyboard backlight automatic brightness, level and battery saving ([#1811](https://github.com/AprilNEA/OpenLogi/pull/1811))
- *(device)* adjust the report rate of mice with 0x8060 or 0x8061 ([#1808](https://github.com/AprilNEA/OpenLogi/pull/1808))
- *(device)* keep multi-platform keyboards on the host OS layout ([#1806](https://github.com/AprilNEA/OpenLogi/pull/1806))
- *(camera)* name webcams that report no USB product string ([#1793](https://github.com/AprilNEA/OpenLogi/pull/1793))
- *(gui)* update macOS through Sparkle ([#1744](https://github.com/AprilNEA/OpenLogi/pull/1744))
- *(core)* add an action that holds modifiers and taps the key once ([#1161](https://github.com/AprilNEA/OpenLogi/pull/1161))
- *(gui)* add custom-shortcut Tap/Hold recorder to the button picker ([#1396](https://github.com/AprilNEA/OpenLogi/pull/1396))
- *(hook)* reverse the wheel in software for devices without 0x2121 ([#847](https://github.com/AprilNEA/OpenLogi/pull/847))
- *(gui)* add precise camera control entry ([#1047](https://github.com/AprilNEA/OpenLogi/pull/1047))
- *(camera)* expose pan, tilt, gain and backlight compensation ([#1020](https://github.com/AprilNEA/OpenLogi/pull/1020))
- *(device)* Detect Logitech G735 headset dongle ([#1040](https://github.com/AprilNEA/OpenLogi/pull/1040))

### Fixed

- *(hook)* keep the pixel delta when inverting a macOS wheel event ([#1827](https://github.com/AprilNEA/OpenLogi/pull/1827))
- *(hook)* keep software scroll inversion applied when the agent intercepts the wheel ([#1749](https://github.com/AprilNEA/OpenLogi/pull/1749))
- *(overlay)* configure accessory policy after GPUI initialization ([#1814](https://github.com/AprilNEA/OpenLogi/pull/1814))
- *(agent)* hand off capture across receiver routes ([#1198](https://github.com/AprilNEA/OpenLogi/pull/1198))
- *(linux)* open the Actions Ring at the cursor on Wayland ([#1004](https://github.com/AprilNEA/OpenLogi/pull/1004))
- *(agent)* queue HID requests before response timeout ([#936](https://github.com/AprilNEA/OpenLogi/pull/936))
- *(agent)* anchor the recovery-scan timer to scan start, not scan end ([#1809](https://github.com/AprilNEA/OpenLogi/pull/1809))
- *(gui)* gate debug diagnostics imports in release builds ([#1815](https://github.com/AprilNEA/OpenLogi/pull/1815))
- *(scroll)* post phaseless continuous scroll events on macOS ([#1157](https://github.com/AprilNEA/OpenLogi/pull/1157))
- *(device)* discard the stale first raw-XY report of every gesture hold ([#1786](https://github.com/AprilNEA/OpenLogi/pull/1786))
- *(agent)* divert a keyboard key explicitly bound to Action::None ([#1819](https://github.com/AprilNEA/OpenLogi/pull/1819))
- *(device)* don't let a stuck Empty host-slot status refuse a real pairing ([#1813](https://github.com/AprilNEA/OpenLogi/pull/1813))
- *(linux)* settle the uinput action device before its first emit ([#1810](https://github.com/AprilNEA/OpenLogi/pull/1810))
- *(device)* refuse haptic plays while 0x19b0 reports a non-zero status ([#1817](https://github.com/AprilNEA/OpenLogi/pull/1817))
- *(device)* play only the haptic waveforms the device advertises ([#1796](https://github.com/AprilNEA/OpenLogi/pull/1796))
- *(device)* drive Fn-lock on keyboards that only have 0x40a0 ([#1792](https://github.com/AprilNEA/OpenLogi/pull/1792))
- *(device)* re-read settings the device changes itself ([#1791](https://github.com/AprilNEA/OpenLogi/pull/1791))
- *(hidpp)* read a non-BCD 0x0003 firmware version as binary ([#1790](https://github.com/AprilNEA/OpenLogi/pull/1790))
- *(hidpp)* check the echoed index in 0x8070/0x8071 info and 0x0007 name reads ([#1789](https://github.com/AprilNEA/OpenLogi/pull/1789))
- *(device)* report no percentage for a 0x1004 battery without a gauge ([#1788](https://github.com/AprilNEA/OpenLogi/pull/1788))
- *(device)* wait for the Unifying lock to open before searching ([#1785](https://github.com/AprilNEA/OpenLogi/pull/1785))
- *(device)* reconcile inventory on 0x1000/0x1001 battery broadcasts ([#1787](https://github.com/AprilNEA/OpenLogi/pull/1787))
- *(hidpp)* treat a Bolt protocol byte in 0x41 as an encrypted link ([#1784](https://github.com/AprilNEA/OpenLogi/pull/1784))
- *(hidpp)* refuse a short 0x40A3 reply instead of zero-filling it ([#1782](https://github.com/AprilNEA/OpenLogi/pull/1782))
- *(hidpp)* keep 0x0003 firmware entity types without a name ([#1783](https://github.com/AprilNEA/OpenLogi/pull/1783))
- *(hidpp)* decode 0x1c00 empty actions and status, and 0x4531 OS bits ([#1781](https://github.com/AprilNEA/OpenLogi/pull/1781))
- *(hidpp)* decode every 0x2121 capability flag and the horizontal delta ([#1780](https://github.com/AprilNEA/OpenLogi/pull/1780))
- *(hidpp)* hold 0x8060 and 0x8061 rates to what the features define ([#1779](https://github.com/AprilNEA/OpenLogi/pull/1779))
- *(device)* end a thumb-wheel roll whose Stop never arrives ([#1777](https://github.com/AprilNEA/OpenLogi/pull/1777))
- *(hidpp)* require the sensor echo in DPI replies ([#1776](https://github.com/AprilNEA/OpenLogi/pull/1776))
- *(agent-core)* close the RGB release races left by #1769 ([#1770](https://github.com/AprilNEA/OpenLogi/pull/1770))
- *(device)* confirm SmartShift writes from the device's reply ([#1775](https://github.com/AprilNEA/OpenLogi/pull/1775))
- *(device)* confirm the haptic repair from the device's reply ([#1773](https://github.com/AprilNEA/OpenLogi/pull/1773))
- *(hidpp)* refuse short 0x1990 info and level replies ([#1772](https://github.com/AprilNEA/OpenLogi/pull/1772))
- *(hidpp)* require the 0x8081 zone echo before reporting a write ([#1771](https://github.com/AprilNEA/OpenLogi/pull/1771))
- *(device)* own RGB software control for the agent session ([#1769](https://github.com/AprilNEA/OpenLogi/pull/1769))
- *(device)* stop committing 0x8080 frames the keyboard rejected ([#1764](https://github.com/AprilNEA/OpenLogi/pull/1764))
- *(device)* stop misreading 0x1000 and 0x1001 battery states ([#1768](https://github.com/AprilNEA/OpenLogi/pull/1768))
- *(device)* give the Litra Beam its own brightness range ([#1763](https://github.com/AprilNEA/OpenLogi/pull/1763))
- *(device)* write SmartShift torque and DPI only as the device advertises ([#1759](https://github.com/AprilNEA/OpenLogi/pull/1759))
- *(device)* encode 0x8080 tail frames and 0x8070 fixed colour per device ([#1758](https://github.com/AprilNEA/OpenLogi/pull/1758))
- *(hidpp)* preserve device state OpenLogi does not own on writes ([#1753](https://github.com/AprilNEA/OpenLogi/pull/1753))
- *(hidpp)* write each 0x0007 name chunk at its own offset ([#1767](https://github.com/AprilNEA/OpenLogi/pull/1767))
- *(hidpp)* read the 0x4530 platform with function 0 ([#1766](https://github.com/AprilNEA/OpenLogi/pull/1766))
- *(hidpp)* write 0x1990 non-linear level tables whole ([#1765](https://github.com/AprilNEA/OpenLogi/pull/1765))
- *(camera)* pass the pan/tilt payload by value ([#1740](https://github.com/AprilNEA/OpenLogi/pull/1740))
- *(overlay)* properly position and scale Actions Ring on Windows mixed-DPI displays ([#1745](https://github.com/AprilNEA/OpenLogi/pull/1745))
- *(agent)* reapply volatile settings on device reconnection and retry disagreeing DPI writes ([#1270](https://github.com/AprilNEA/OpenLogi/pull/1270))
- *(camera)* collapse a Brio's IR node into one Linux camera entry ([#1234](https://github.com/AprilNEA/OpenLogi/pull/1234))
- *(gui)* give MenuRow-based list rows an accessible name ([#1448](https://github.com/AprilNEA/OpenLogi/pull/1448))
- *(gui)* open the config folder from the fail-closed config screen ([#942](https://github.com/AprilNEA/OpenLogi/pull/942))
- *(inject)* give App Expose/Mission Control/Show Desktop/Launchpad a GNOME implementation ([#1446](https://github.com/AprilNEA/OpenLogi/pull/1446))
- *(gui)* render camera depots that ship no hotspot metadata ([#1265](https://github.com/AprilNEA/OpenLogi/pull/1265))
- *(assets)* resolve variants for depots whose manifests key on depot name or stem ([#1295](https://github.com/AprilNEA/OpenLogi/pull/1295))
- *(inject)* send hi-res wheel events for Linux scroll actions (by @RisenID) ([#1719](https://github.com/AprilNEA/OpenLogi/pull/1719))
- *(device)* omit raw-xy flags when diverting or restoring keyboard controls ([#1726](https://github.com/AprilNEA/OpenLogi/pull/1726))
- *(hid)* capture alternate gesture controls ([#1561](https://github.com/AprilNEA/OpenLogi/pull/1561))
- *(overlay)* set the macOS activation policy before gpui_platform starts ([#1692](https://github.com/AprilNEA/OpenLogi/pull/1692))
- *(i18n)* translate the custom-action input error in Czech ([#1728](https://github.com/AprilNEA/OpenLogi/pull/1728))
- *(linux)* retain fixture corpus in nix test source
- *(agent)* honor an overflow cancel from a generation the scroll worker has not seen ([#1720](https://github.com/AprilNEA/OpenLogi/pull/1720))
- *(agent)* emit scroll input queued across a smoothing toggle instead of dropping it ([#1721](https://github.com/AprilNEA/OpenLogi/pull/1721))
- *(windows)* enable HID++ side-button gestures ([#1635](https://github.com/AprilNEA/OpenLogi/pull/1635))
- *(i18n)* use Spain's Spanish terms in the es catalog ([#1326](https://github.com/AprilNEA/OpenLogi/pull/1326))
- *(hook)* forward low-res wheel events when the hi-res event passes through ([#1693](https://github.com/AprilNEA/OpenLogi/pull/1693))
- *(inject)* distinguish Linux Capture Region from Screenshot ([#1433](https://github.com/AprilNEA/OpenLogi/pull/1433))
- *(gui)* draw the client-side titlebar only where the compositor declines one ([#945](https://github.com/AprilNEA/OpenLogi/pull/945))
- *(cli)* let macOS prompt for Input Monitoring before diag opens a device ([#1256](https://github.com/AprilNEA/OpenLogi/pull/1256))
- *(hook)* carry the physical mouse's vendor/product ID onto its uinput mirror ([#1453](https://github.com/AprilNEA/OpenLogi/pull/1453))
- *(gui)* let the theme card name shrink so the badge fits ([#1435](https://github.com/AprilNEA/OpenLogi/pull/1435))
- *(gui)* prefer the Buttons panel over Keys when kind resolution is wrong ([#1702](https://github.com/AprilNEA/OpenLogi/pull/1702))

## [0.8.13] - 2026-10-09

### Added

- *(hidpp)* implement pointer motion scaling ([#1347](https://github.com/AprilNEA/OpenLogi/pull/1347))
- *(gui)* add custom actions to the mouse picker ([#1452](https://github.com/AprilNEA/OpenLogi/pull/1452))
- *(hid)* add G733 battery and power-state support ([#1601](https://github.com/AprilNEA/OpenLogi/pull/1601))
- *(hid)* recognize POWERPLAY receiver ([#1267](https://github.com/AprilNEA/OpenLogi/pull/1267))

### Fixed

- *(hook)* identify unbundled macos applications ([#1469](https://github.com/AprilNEA/OpenLogi/pull/1469))
- *(inject)* restore macos 27 space swipes ([#1703](https://github.com/AprilNEA/OpenLogi/pull/1703))
- *(gui)* show friendly names for Windows app profiles ([#1463](https://github.com/AprilNEA/OpenLogi/pull/1463))
- *(core)* resolve connection transport from live routes ([#1367](https://github.com/AprilNEA/OpenLogi/pull/1367))
- *(gui)* restore the config-error folder action ([#1458](https://github.com/AprilNEA/OpenLogi/pull/1458))
- *(macos)* respect the selected Apple developer directory ([#1457](https://github.com/AprilNEA/OpenLogi/pull/1457))
- *(i18n)* improve Turkish catalog wording ([#1415](https://github.com/AprilNEA/OpenLogi/pull/1415))
- *(agent)* repeat thumb-wheel volume actions with swipe distance ([#1455](https://github.com/AprilNEA/OpenLogi/pull/1455))
- *(linux)* localize desktop entry comment in Spanish ([#1468](https://github.com/AprilNEA/OpenLogi/pull/1468))

## [0.8.12] - 2026-10-09

### Added

- *(i18n)* add Czech locale ([#1669](https://github.com/AprilNEA/OpenLogi/pull/1669))
- *(cli)* persist verified automation settings with save

### Fixed

- *(macos)* preserve pixel precision in synthetic scroll events ([#1156](https://github.com/AprilNEA/OpenLogi/pull/1156))
- *(gui)* recognize MX Ergo precision-mode button slot ([#1391](https://github.com/AprilNEA/OpenLogi/pull/1391))
- *(gui)* show wheel controls without adjustable dpi ([#1369](https://github.com/AprilNEA/OpenLogi/pull/1369))
- *(cli)* show Linux udev guidance for device access failures ([#1348](https://github.com/AprilNEA/OpenLogi/pull/1348))
- *(gui)* wrap the About page links without clipping ([#885](https://github.com/AprilNEA/OpenLogi/pull/885))
- *(i18n)* track locale catalogs as build inputs ([#1327](https://github.com/AprilNEA/OpenLogi/pull/1327))
- *(gui)* keep the action library scrollbar in its viewport ([#1360](https://github.com/AprilNEA/OpenLogi/pull/1360))
- *(agent)* fall back to focus when the pointer target is unidentified ([#1648](https://github.com/AprilNEA/OpenLogi/pull/1648))
- *(gui)* scale configuration labels with interface text ([#1627](https://github.com/AprilNEA/OpenLogi/pull/1627))
- *(agent)* restore ring toggle and publish expired sessions ([#1665](https://github.com/AprilNEA/OpenLogi/pull/1665))
- *(gui)* show the actual update host in the consent dialog ([#1629](https://github.com/AprilNEA/OpenLogi/pull/1629))
- *(hook)* restore the short watchdog budget before tap teardown ([#1600](https://github.com/AprilNEA/OpenLogi/pull/1600))
- *(core)* preserve symlinked configuration targets ([#1642](https://github.com/AprilNEA/OpenLogi/pull/1642))
- *(agent)* phase horizontal thumb-wheel scroll when smoothing is off ([#1689](https://github.com/AprilNEA/OpenLogi/pull/1689))
- *(hid)* exclude foreign reports from fixture captures ([#1373](https://github.com/AprilNEA/OpenLogi/pull/1373))
- *(gui)* render pointer pairing passkey icons with theme colors ([#1640](https://github.com/AprilNEA/OpenLogi/pull/1640))
- *(gui)* keep the device toggle visible with long captions ([#1670](https://github.com/AprilNEA/OpenLogi/pull/1670))
- *(gui)* truncate long function-key names and retain tooltips ([#1691](https://github.com/AprilNEA/OpenLogi/pull/1691))
- *(hid)* recognize Lightspeed receiver 046d:c541 ([#1679](https://github.com/AprilNEA/OpenLogi/pull/1679))
- *(gui)* use configured DPI while the live read is unavailable ([#1628](https://github.com/AprilNEA/OpenLogi/pull/1628))
- *(core)* serialize configuration saves across processes

## [0.8.11] - 2026-10-02

### Added

- *(linux)* add verified release installer ([#1109](https://github.com/AprilNEA/OpenLogi/pull/1109))

### Fixed

- clear the lints rustc 1.99 raises on untouched code ([#1638](https://github.com/AprilNEA/OpenLogi/pull/1638))
- *(core)* match Actions Ring layouts with the per-app selector ([#643](https://github.com/AprilNEA/OpenLogi/pull/643))
- *(macos)* drive the device-I/O gate from powerd instead of workspace notifications ([#1323](https://github.com/AprilNEA/OpenLogi/pull/1323))
- *(macos)* confirm desktop switches with private space APIs ([#1586](https://github.com/AprilNEA/OpenLogi/pull/1586))
- *(agent)* recognize an overlay tenant by any image we ever shipped ([#871](https://github.com/AprilNEA/OpenLogi/pull/871))
- *(macos)* press Back and Forward as the frontmost app's menu item ([#1622](https://github.com/AprilNEA/OpenLogi/pull/1622))

## [0.8.10] - 2026-09-30

### Added

- *(agent)* read privacy grants on notification instead of a 1.2 s poll
- *(hook)* probe the Accessibility grant on cue, with a heartbeat backstop
- *(core)* add a Super modifier and make Win/Meta name it ([#1387](https://github.com/AprilNEA/OpenLogi/pull/1387))
- *(keyboard)* key controls by HID++ control ID, fix Keys tab and Fn-lock ([#1604](https://github.com/AprilNEA/OpenLogi/pull/1604))

### Fixed

- *(hook)* charge the callback watchdog's first poll from its spawn
- *(hook)* give the callback watchdog the same watched-time rule
- *(hook)* discount only the watchdog gaps that spanned a kernel sleep or wake
- *(hook)* do not charge the tap thread for time the watchdog was not running
- *(hook)* give the macOS tap's capability probes their own watchdog budget
- *(agent)* keep the armed-session record whole and clear it on the Quit fallback
- *(agent)* re-arm a crash respawn instead of going dormant
- *(macos)* press shortcut keys where the active layout types them ([#948](https://github.com/AprilNEA/OpenLogi/pull/948))
- *(gui)* unpair a forgotten receiver device so it stays deleted ([#1617](https://github.com/AprilNEA/OpenLogi/pull/1617))
- *(macos)* keep the hook from hearing the keys OpenLogi posts ([#1618](https://github.com/AprilNEA/OpenLogi/pull/1618))

## [0.8.9] - 2026-09-27

### Fixed

- *(hook)* use AppKit for macOS pointer hit testing ([#1568](https://github.com/AprilNEA/OpenLogi/pull/1568))
- *(gui)* repair missing launchd agent jobs ([#1303](https://github.com/AprilNEA/OpenLogi/pull/1303))
- *(hook)* stop leaking GNOME observer sockets ([#1418](https://github.com/AprilNEA/OpenLogi/pull/1418))
- *(gui)* correct thumb-wheel volume preset labels ([#1436](https://github.com/AprilNEA/OpenLogi/pull/1436))

## [0.8.8] - 2026-09-25

### Added

- *(gui)* add safe per-app profile reset and complete removal
- *(hid)* recognise Nano receiver 046d:c534 (MK270, MK295) ([#1456](https://github.com/AprilNEA/OpenLogi/pull/1456))

### Fixed

- *(gui)* prefer firmware codename over catalog name for M650 variants ([#1366](https://github.com/AprilNEA/OpenLogi/pull/1366))
- *(i18n)* clarify which app editors close after deletion
- *(gui)* render profile confirmation dialogs in the main window
- *(agent)* divert a single-bound gesture button ([#1569](https://github.com/AprilNEA/OpenLogi/pull/1569))

## [0.8.7] - 2026-09-23

### Added

- *(agent)* default mouse profiles to pointer context
- *(hook)* expose native pointer window context

## [0.8.6] - 2026-09-19

### Added

- *(gui)* show installation source in update settings
- *(gui)* detect installation ownership across platforms
- *(xtask)* model the Windows test job in the local CI runner
- *(core)* own the function-row vocabulary in one FunctionKey

### Changed

- *(gui)* resolve each device's assets once per asset generation
- *(gui)* build the asset resolver once at startup

### Fixed

- *(agent)* log a DPI or SmartShift write only once one is scheduled
- *(agent)* say why a background write was skipped
- *(agent)* start the HID++ watchers through one named worker shell
- *(xtask)* read ci.yml's wrapped commands under either line ending
- *(gui)* replace the asset resolver after a failed sync too
- *(gui)* keep a snapped sync off a slider mid-drag
- *(gui)* show the dragged value beside a lighting slider
- *(gui)* clamp camera control values through the ordered range
- *(gui)* re-seat the thumb-wheel sensitivity slider after a rolled-back save
- *(cli)* stop telling users Unifying receivers are not surfaced
- *(cli)* tell a timed-out profile capture what to do next
- *(ipc)* start the handshake deadline before the socket is reached
- *(cli)* stop naming the agent lock file outside its owner
- *(gui)* keep the relaunch notice ahead of the unreachable one
- *(gui)* hold a config reload until the agent connects

## [0.8.5] - 2026-09-16

### Added

- *(gui)* expose supported button gestures
- *(agent)* support dpi button gestures

### Fixed

- *(gui)* declare the alignment bespoke buttons relied on
- *(gui)* pin ChoiceCard to a column under gpui-kit 0.6
- *(gui)* require measured raw-xy support for dpi gestures
- *(agent)* honor per-app overrides for hidpp gestures
- *(core)* preserve existing middle click gestures
- *(hid)* preserve warm cache after a failed initial probe
- *(inventory)* hold unattributed cache entries for a node deferred before its first probe
- *(inventory)* hold a deferred node's cache entries out of miss aging
- *(inventory)* take a receiver's register phase before its I/O budget starts
- *(hid)* every receiver register caller takes the node's register phase
- *(hidpp)* quarantine an abandoned request's reply even for a byte-identical re-ask
- *(inventory)* settle a deferred receiver probe without counting a failure
- *(hid)* defer a receiver probe that cannot take the register-phase lock
- *(hidpp)* keep an abandoned request's header reserved until its reply lands
- *(hid)* lease HID++ software ids per node, not per host
- *(hidpp)* never keep two requests with one reply header in flight
- *(hid)* serialise a receiver's register phase across OpenLogi processes
- *(hid)* lease HID++ software ids across OpenLogi processes
- *(hidpp)* match sub-register reads on the echoed sub-register byte
- *(linux)* serialise autostart reconciles and claim the marker atomically
- *(linux)* preserve systemd unit and enablement ownership
- *(gui)* resolve depot metadata named only by the manifest

## [0.8.4] - 2026-09-15

### Added

- *(hid)* support cancellation-safe rgb-effects lighting
- *(cli)* add fixture contribution wizard
- *(cli)* verify fixture corpus directories
- *(cli)* capture semantic device profiles
- *(device)* add fixture identity ledger
- *(cli)* record privacy-safe fixture cases
- *(agent)* add injectable hardware context
- *(agent)* complete semantic profile reads
- *(hid)* build sanitized cassettes from recordings
- *(device)* add deterministic replay barriers
- *(device)* add canonical synthetic profile
- *(agent)* drive mock from device profiles
- *(device)* complete semantic device profiles
- *(hid)* add bounded native traffic recording
- *(hid)* add strict device replay foundation
- *(hidpp)* add channel observation API
- *(gui)* add snapshot projection boundary
- *(i18n)* migrate catalogs to semantic TOML keys ([#1169](https://github.com/AprilNEA/OpenLogi/pull/1169))

### Changed

- *(i18n)* avoid copying borrowed translations ([#1184](https://github.com/AprilNEA/OpenLogi/pull/1184))

### Fixed

- *(gui)* keep update consent buttons visible
- *(cli)* select rgb devices through receiver routes
- *(camera)* require a stored frame before reporting startup
- *(gui)* retry a camera preview that failed to start
- *(camera)* refuse a camera another application is streaming
- *(deps)* update rustls to address RUSTSEC-2026-0285
- *(macos)* preserve device isolation and harden Safari dispatch
- *(macos)* bind Safari navigation to press-time process
- *(cli)* enforce fixture corpus and capture safety checks
- *(hid)* enforce receiver slot state during cassette replay
- *(fixture)* enforce read-only protocol and case relationships
- *(cli)* hold agent ownership throughout fixture capture
- *(cli)* use shared fixture identity policy
- *(hid)* retain suspended open evidence
- *(hid)* reject unknown nested fixture fields
- *(gui)* stop linking SMAppServiceErrorDomain so macOS 13 and 14 can launch
- *(gui)* place Windows actions ring in physical monitor coordinates ([#1319](https://github.com/AprilNEA/OpenLogi/pull/1319))
- *(agent)* avoid capture recovery deadline busy loops ([#1321](https://github.com/AprilNEA/OpenLogi/pull/1321))
- *(agent)* fence queued pairing discovery after selection ([#1320](https://github.com/AprilNEA/OpenLogi/pull/1320))
- *(core)* stop seeding Back/Forward with a divertable default ([#1225](https://github.com/AprilNEA/OpenLogi/pull/1225))
- *(linux)* declare F13-F20 in uinput key capabilities ([#1224](https://github.com/AprilNEA/OpenLogi/pull/1224))
- *(agent)* keep terminal exit responsive during replacement
- *(agent)* recover host-switch controls across channel retirement
- *(agent)* restore diverted controls before process exit
- *(hook)* normalize Windows cursor position to DIP scale ([#1246](https://github.com/AprilNEA/OpenLogi/pull/1246))
- add Debian runtime dependencies ([#1249](https://github.com/AprilNEA/OpenLogi/pull/1249))
- *(i18n)* correct mistranslations in the Spanish catalog ([#1315](https://github.com/AprilNEA/OpenLogi/pull/1315))
- *(docs)* fix typo in installation guide ([#1189](https://github.com/AprilNEA/OpenLogi/pull/1189))
- *(hid)* keep pairing phase after device selection ([#1181](https://github.com/AprilNEA/OpenLogi/pull/1181))
- *(i18n)* refine French asset and control descriptions ([#1278](https://github.com/AprilNEA/OpenLogi/pull/1278))
- *(i18n)* polish Brazilian Portuguese profile and settings copy ([#1276](https://github.com/AprilNEA/OpenLogi/pull/1276))
- *(i18n)* avoid repeating device headings in count captions
- *(i18n)* localize DPI steps and correct count labels
- *(i18n)* polish supported locale copy ([#1180](https://github.com/AprilNEA/OpenLogi/pull/1180))

## [0.8.3] - 2026-08-30

### Fixed

- *(ci)* repair focused i18n gate and agent guidance ([#1138](https://github.com/AprilNEA/OpenLogi/pull/1138))
- make Actions Ring selectable in action pickers ([#958](https://github.com/AprilNEA/OpenLogi/pull/958))
- *(ci)* align agent guidance with current contracts ([#1139](https://github.com/AprilNEA/OpenLogi/pull/1139))

## [0.8.0] - 2026-08-25

### Added

- *(agent)* dispatch independent long-press actions ([#961](https://github.com/AprilNEA/OpenLogi/pull/961))
- *(gui)* expose smooth scroll control
- *(gui)* persist smooth scroll setting
- *(gui)* add vertical scroll sensitivity control
- *(agent)* apply vertical wheel sensitivity
- *(core)* add vertical scroll sensitivity setting
- *(gui)* rework the card corners and add a device action menu
- *(gui)* articulate the app picker's catalog section
- *(agent)* smooth diverted thumbwheel input
- *(agent)* smooth physical wheel input
- *(agent)* add finite smooth scroll runtime
- *(inject)* add phased smooth scroll output
- *(core)* add smooth scroll preference
- *(inject)* preserve fractional wheel output
- *(gui)* add polished battery indicator ([#983](https://github.com/AprilNEA/OpenLogi/pull/983))
- *(gui)* add installed application catalog picker ([#976](https://github.com/AprilNEA/OpenLogi/pull/976))
- *(agent)* hold shortcut output until button release
- *(gui)* add debug component gallery
- *(gui)* add switchable device gallery views
- *(gui)* replace device carousel with responsive grid
- *(core)* persist custom device names
- *(i18n)* add Turkish (tr) interface locale ([#835](https://github.com/AprilNEA/OpenLogi/pull/835))
- *(agent)* unify button lifecycle
- *(gui)* add scalable interface presets
- *(gui)* make custom controls keyboard-operable ([#916](https://github.com/AprilNEA/OpenLogi/pull/916))
- *(gui)* redesign device configuration workspace
- *(gui)* edit per-app button profiles
- *(gui)* give the binding panels an editing scope
- *(core)* expose the per-app overlays an editor needs
- *(gui)* show which per-app profile is in effect
- *(ipc)* report the foreground application in the agent snapshot
- *(core)* add the foreground-application type
- *(core,gui)* make the main wheel's tilt rebindable (MX anywhere 2s,...) ([#902](https://github.com/AprilNEA/OpenLogi/pull/902))

### Changed

- *(agent)* park idle scroll worker

### Fixed

- *(hid)* preserve diverted wheel reporting ([#992](https://github.com/AprilNEA/OpenLogi/pull/992))
- *(core,gui,agent)* key device settings by identity, not by transport ([#876](https://github.com/AprilNEA/OpenLogi/pull/876))
- *(gui)* type permission badge elements
- *(gui)* close macos render lifetime
- *(gui)* restore rejected scroll sensitivity
- *(gui)* fail closed when forgetting a device cannot be saved
- *(gui)* pin small form controls to the 30 px control height
- *(gui)* drop popover chrome behind the app picker panel
- *(gui)* resolve app icons asynchronously as raw bitmaps
- *(agent)* keep saturated scroll cancellation source-local
- *(agent)* balance concurrent scroll phases
- *(agent)* preserve fractional thumbwheel distance
- *(macos)* preserve fractional wheel deltas
- *(thumbwheel)* scale remapped vertical scrolling ([#925](https://github.com/AprilNEA/OpenLogi/pull/925))
- *(macos)* retain shared held-key ownership
- *(hook)* fail open rejected key releases
- *(agent)* preserve held shortcut lifecycles
- *(gui)* remove stale macos trait imports
- *(gui)* make custom controls keyboard accessible
- *(infra)* speed up orb setup
- *(i18n)* add Turkish device gallery strings
- *(gui)* distinguish same-model cameras
- *(gui)* keep pointer card widths consistent
- *(gui)* wait for SmartShift confirmation
- *(hidpp)* read Unifying link encryption from bit 5, not the software-present bit ([#924](https://github.com/AprilNEA/OpenLogi/pull/924))
- show Windows MSI completion and failure state ([#819](https://github.com/AprilNEA/OpenLogi/pull/819))
- *(hid)* preserve usage pairs in native handle cache ([#882](https://github.com/AprilNEA/OpenLogi/pull/882))
- *(macos)* use reliable async-hid report writes ([#889](https://github.com/AprilNEA/OpenLogi/pull/889))
- *(gui)* adapt profile editors to state events
- *(gui)* let device summary text fill its row
- *(gui)* apply semantic colors to custom controls
- *(gui)* avoid reentering mouse view during render
- *(hid)* skip the arrival retry on a receiver with no pairings
- *(hid)* settle a failed notification-flag write as a failed probe
- *(hid)* honor the arrival event's link status in the Unifying slot probe
- *(hidpp)* correct 0x41 re-broadcast semantics and expose decoding
- *(hid)* trust live Unifying arrival events
- *(hid)* fail fast on unresponsive receivers
- *(macos)* honor XDG state dir in permission diagnostics ([#915](https://github.com/AprilNEA/OpenLogi/pull/915))
- *(gui)* restore full-phrase thumb-wheel preset labels ([#913](https://github.com/AprilNEA/OpenLogi/pull/913))
- *(linux)* restore glibc 2.35 package baseline ([#911](https://github.com/AprilNEA/OpenLogi/pull/911))
- *(mouse)* compose thumb-wheel preset labels from translated action names ([#910](https://github.com/AprilNEA/OpenLogi/pull/910))
- *(gui)* update app state through sync context
- *(gui)* recognize mx ergo wheel tilt metadata ([#905](https://github.com/AprilNEA/OpenLogi/pull/905))
- *(linux)* install the app icon at every indexed hicolor size ([#837](https://github.com/AprilNEA/OpenLogi/pull/837))

## [0.7.10] - 2026-08-23

### Fixed

- *(release)* publish the complete crates.io dependency closure
- *(release)* ignore stale release pull requests during changelog post-processing

## [0.7.9] - 2026-08-23

### Added

- *(cli)* read the running agent's inventory in openlogi list ([#823](https://github.com/AprilNEA/OpenLogi/pull/823))
- *(ipc)* surface HID open failures in agent status ([#822](https://github.com/AprilNEA/OpenLogi/pull/822))

### Fixed

- *(overlay,agent)* stop the anonymous overlay tenant from wedging the Actions Ring ([#848](https://github.com/AprilNEA/OpenLogi/pull/848))
- *(gui)* stop discarding correctly rebuilt device records ([#868](https://github.com/AprilNEA/OpenLogi/pull/868))
- *(thumbwheel)* stop the tap firing App Exposé, and scroll by the wheel's native amount ([#857](https://github.com/AprilNEA/OpenLogi/pull/857))
- *(agent)* follow the picked app icon in the menu bar ([#846](https://github.com/AprilNEA/OpenLogi/pull/846))
- *(nix)* provide git to the sandboxed test phase ([#833](https://github.com/AprilNEA/OpenLogi/pull/833))
- *(gui)* check the open helper's exit status when launching the agent ([#820](https://github.com/AprilNEA/OpenLogi/pull/820))

## [0.7.8] - 2026-08-23

### Added

- *(cli)* read the running agent's inventory in openlogi list ([#823](https://github.com/AprilNEA/OpenLogi/pull/823))
- *(ipc)* surface HID open failures in agent status ([#822](https://github.com/AprilNEA/OpenLogi/pull/822))

### Fixed

- *(thumbwheel)* stop the tap firing App Exposé, and scroll by the wheel's native amount ([#857](https://github.com/AprilNEA/OpenLogi/pull/857))
- *(agent)* follow the picked app icon in the menu bar ([#846](https://github.com/AprilNEA/OpenLogi/pull/846))
- *(nix)* provide git to the sandboxed test phase ([#833](https://github.com/AprilNEA/OpenLogi/pull/833))
- *(gui)* check the open helper's exit status when launching the agent ([#820](https://github.com/AprilNEA/OpenLogi/pull/820))

## [0.7.7] - 2026-08-23

0.7.5 and 0.7.6 were tagged but never published — their macOS packaging
failed before any artifact was uploaded — so everything they contained
ships here.

### Added

- *(hid)* recognise Lightspeed receiver 046d:c54d (PRO X SUPERLIGHT 2 DEX) ([#811](https://github.com/AprilNEA/OpenLogi/pull/811))
- *(gui)* wear and pick the app icon
- *(core)* persist which app icon the user picked
- *(camera)* add anti-flicker and low-light controls ([#793](https://github.com/AprilNEA/OpenLogi/pull/793))
- *(cli)* report feature flags and firmware entities in diag features ([#690](https://github.com/AprilNEA/OpenLogi/pull/690))
- *(i18n)* add Ukrainian (uk) locale ([#715](https://github.com/AprilNEA/OpenLogi/pull/715))

### Fixed

- *(ci)* build both macOS legs with an Icon Composer-capable Xcode ([#815](https://github.com/AprilNEA/OpenLogi/pull/815))
- *(agent)* make macOS permission failures diagnosable ([#817](https://github.com/AprilNEA/OpenLogi/pull/817))
- *(release)* trust release-plz no-op results
- *(release)* use changelog as release PR body
- *(hid)* park the Windows HID read on a permanently dead handle ([#779](https://github.com/AprilNEA/OpenLogi/pull/779))
- *(hid)* take async-hid 0.5.3 so a denied HID open stops leaking ([#804](https://github.com/AprilNEA/OpenLogi/pull/804))
- *(ipc)* surface Input Monitoring via agent status and fix registry_model_id bincode ([#760](https://github.com/AprilNEA/OpenLogi/pull/760))
- *(agent)* an unreadable stat breaks the absence run
- *(agent)* only confirmed absence may condemn the agent
- *(agent)* shut down when the app is uninstalled
- *(gui)* only wear an app icon the config kept
- *(hook)* keep macOS tap lifecycle instance-owned
- *(hook)* keep the idempotent re-enable, budget only the OS-driven one
- *(agent)* release the input hook on SIGTERM and SIGINT
- *(hook)* detect Accessibility revocation with a live tap probe
- *(ci)* make the wasm job's drift check independent of the host
- *(xtask)* skip the ci.yml drift tests where CI metadata is absent

## [0.7.4] - 2026-08-21

### Added

- *(hid)* support G602 nano receiver ([#684](https://github.com/AprilNEA/OpenLogi/pull/684))

### Fixed

- *(hid)* surface the 0xc539 dongle as a Lightspeed receiver, not Unifying ([#665](https://github.com/AprilNEA/OpenLogi/pull/665))
- *(ci)* make the MSRV job actually pin the toolchain it installs
- *(camera)* finish the 1.98 chunks_exact sweep in the platform backends
- satisfy the lints Rust 1.98 added

## [0.7.3] - 2026-08-20

### Fixed

- *(xtask)* build the overlay the Linux package installs

## [0.7.2] - 2026-08-20

### Added

- *(ipc)* identify each agent run behind a frozen handshake

### Changed

- *(gui)* stop scanning for cameras with no window open

### Fixed

- *(overlay)* prevent GPUI from exiting on window close ([#700](https://github.com/AprilNEA/OpenLogi/pull/700))
- *(gui)* give the auxiliary windows the app's real Wayland identity
- *(gui)* use the GPUI executor timer, not tokio::time::interval, for camera scans ([#686](https://github.com/AprilNEA/OpenLogi/pull/686))
- *(overlay)* use the workspace's Duration idioms for the give-up clock
- *(agent)* ask the overlay to leave before quitting
- *(overlay)* give up when no agent answers for a minute
- *(core)* resolve the binding module's intra-doc links
- *(core)* keep dev builds on the dev profile after the suffix rename
- *(agent)* supervise the overlay role instead of launching into it
- *(gui)* bind the Actions Ring overlay to one agent run
- *(agent)* reapply volatile settings after Windows resume ([#639](https://github.com/AprilNEA/OpenLogi/pull/639))

## [0.7.1] - 2026-08-15

### Added

- *(gui)* add a reversed Volume preset for the thumb wheel ([#608](https://github.com/AprilNEA/OpenLogi/pull/608))

### Fixed

- *(agent)* request Input Monitoring access at startup on macOS ([#607](https://github.com/AprilNEA/OpenLogi/pull/607))
- *(infra)* stop ignoring the committed Amp orb lifecycle scripts ([#637](https://github.com/AprilNEA/OpenLogi/pull/637))
- *(assets)* trust the OS certificate store, not bundled Mozilla roots ([#634](https://github.com/AprilNEA/OpenLogi/pull/634))
- *(hid)* never switch a device to a host slot it is not paired on ([#631](https://github.com/AprilNEA/OpenLogi/pull/631))

## [0.7.0] - 2026-08-16

A minor bump rather than a patch: your `config.toml` is now read strictly and
never silently replaced, and the GUI↔agent protocol moved to v17. Both change
observable behaviour, so they do not belong in a patch release.

### Highlights

- **Your config is no longer silently discarded.** A malformed, hand-edited, or
  future-schema `config.toml` used to fall back to defaults without saying so —
  losing every binding in it. It is now parsed strictly (unknown, obsolete, and
  out-of-range fields are rejected with the file path and TOML location), and
  the failure is shown in the window instead of being papered over. Saves keep
  your comments and formatting, and a file edited behind OpenLogi's back is
  refused rather than overwritten.
- **Mice and keyboards that speak only the newer HID++ features work now.** A
  mouse exposing `0x2202 ExtendedAdjustableDpi` without the older `0x2201` used
  to get a DPI panel where every read and write failed; a keyboard exposing
  `0x8081 PerKeyLighting2` without `0x8080` got no lighting tab at all. Both are
  driven properly. ([#629](https://github.com/AprilNEA/OpenLogi/pull/629))
- **The Actions Ring is reliable under repeat use.** Haptics no longer fire from
  a retired session, a stale feature handle can no longer be reused across a
  reconnect, and the ring stays alive as long as it is clickable.
  ([#596](https://github.com/AprilNEA/OpenLogi/pull/596),
  [#597](https://github.com/AprilNEA/OpenLogi/pull/597),
  [#598](https://github.com/AprilNEA/OpenLogi/pull/598),
  [#599](https://github.com/AprilNEA/OpenLogi/pull/599))
- **Windows camera control stops leaking.** Every COM and Media Foundation
  initialization is now paired with its release, and a UVC entity scan stays
  inside its own VideoControl block instead of walking into a neighbour's.

### Upgrade notes

- `schema_version` is `4`; v1–v4 configs still migrate automatically. A config
  that fails to parse now surfaces an error rather than resetting to defaults —
  see [Editing and recovery](docs/CONFIGURATION.md) if OpenLogi reports one.
  `docs/config.example.toml` is a tested canonical example.
- The GUI and agent negotiate protocol v17. A stale agent left running from an
  older install is detected and replaced; no action is needed.

### Changed

- *(gui)* build fallbacks lazily

### Fixed

- *(config)* harden schema and persistence ([#604](https://github.com/AprilNEA/OpenLogi/pull/604))
- *(hid)* drive 0x2202 DPI and 0x8081 lighting, not just their predecessors ([#629](https://github.com/AprilNEA/OpenLogi/pull/629))
- *(release)* put openlogi-camera in the workspace version group ([#618](https://github.com/AprilNEA/OpenLogi/pull/618))
- *(agent)* bound the background lighting write by WRITE_BUDGET
- *(camera)* pair every COM and Media Foundation initialization
- *(camera)* scope a UVC entity scan to its own VideoControl block
- *(camera)* release every activate Media Foundation hands back
- keep the ring session alive as long as the ring is clickable ([#599](https://github.com/AprilNEA/OpenLogi/pull/599))
- *(agent)* bound the Actions Ring haptic worker to the session it serves ([#598](https://github.com/AprilNEA/OpenLogi/pull/598))
- *(hid)* never cache a haptic feature for a retired channel ([#597](https://github.com/AprilNEA/OpenLogi/pull/597))
- *(hid)* four defects from the Actions Ring review ([#596](https://github.com/AprilNEA/OpenLogi/pull/596))
- *(xtask)* stamp and verify the macOS bundle identity per channel

## [0.6.27] - 2026-08-13

### Added

- *(gui)* dismiss the Actions Ring on a click outside it ([#591](https://github.com/AprilNEA/OpenLogi/pull/591))
- *(agent)* pressing the ring trigger again dismisses the Actions Ring ([#592](https://github.com/AprilNEA/OpenLogi/pull/592))
- *(agent)* add a hardware-free mock agent for GUI development ([#568](https://github.com/AprilNEA/OpenLogi/pull/568))
- per-slot custom labels for the Actions Ring ([#584](https://github.com/AprilNEA/OpenLogi/pull/584))
- *(core)* support stable Windows app selectors ([#572](https://github.com/AprilNEA/OpenLogi/pull/572))
- *(gui)* add capability-driven actions ring ([#528](https://github.com/AprilNEA/OpenLogi/pull/528))
- *(hid)* persist the immutable probe cache across restarts ([#564](https://github.com/AprilNEA/OpenLogi/pull/564))
- *(gui)* back navigation via the mouse's back button and Alt+Left ([#563](https://github.com/AprilNEA/OpenLogi/pull/563))
- capture the MX Master 4 haptic panel as a first-class control ([#565](https://github.com/AprilNEA/OpenLogi/pull/565))
- *(hid)* recognise Lightspeed receiver 046d:c547 (G915, G502 X) ([#574](https://github.com/AprilNEA/OpenLogi/pull/574))
- *(hid,hidpp)* read battery over BatteryVoltage (0x1001) ([#575](https://github.com/AprilNEA/OpenLogi/pull/575))

### Fixed

- *(gui)* open the Actions Ring on the display containing the cursor ([#588](https://github.com/AprilNEA/OpenLogi/pull/588))
- *(hid)* detect and recover dead-delivery HID channels ([#589](https://github.com/AprilNEA/OpenLogi/pull/589))
- Actions Ring haptic reliability — coalescing, feature cache, firmware arming, deadlock guards ([#590](https://github.com/AprilNEA/OpenLogi/pull/590))
- *(agent)* implement the Actions Ring IPC surface in the mock agent ([#587](https://github.com/AprilNEA/OpenLogi/pull/587))
- *(gui)* redraw the Actions Ring on hover changes ([#585](https://github.com/AprilNEA/OpenLogi/pull/585))
- *(hid)* widen the Bolt per-slot probe budget for high-latency USB paths ([#562](https://github.com/AprilNEA/OpenLogi/pull/562))
- *(macos)* prevent corrupted small app icons ([#570](https://github.com/AprilNEA/OpenLogi/pull/570))
- *(hook)* release macOS tap after accessibility revocation ([#578](https://github.com/AprilNEA/OpenLogi/pull/578))
- *(ui)* prevent middle and thumb wheel popover flicker ([#559](https://github.com/AprilNEA/OpenLogi/pull/559))

## [0.6.26] - 2026-08-10

### Fixed

- *(macos)* add camera hardened-runtime entitlement ([#557](https://github.com/AprilNEA/OpenLogi/pull/557))

## [0.6.25] - 2026-08-10

### Added

- per-device capture with plan-driven sessions ([#419](https://github.com/AprilNEA/OpenLogi/pull/419))
- *(hid)* recognise Lightspeed nano receivers (G-series, e.g. G305) ([#388](https://github.com/AprilNEA/OpenLogi/pull/388))
- add MX Master 2S (3S) thumb wheel bindings ([#525](https://github.com/AprilNEA/OpenLogi/pull/525))

### Fixed

- *(i18n)* add camera permission locale keys ([#554](https://github.com/AprilNEA/OpenLogi/pull/554))
- *(hook)* capture keyboard events on windows ([#548](https://github.com/AprilNEA/OpenLogi/pull/548))
- *(gui,camera,xtask)* make Camera permission grantable on macOS ([#550](https://github.com/AprilNEA/OpenLogi/pull/550))
- *(ci)* merge Crowdin downloads into locale catalogs ([#553](https://github.com/AprilNEA/OpenLogi/pull/553))
- *(i18n)* skip Crowdin English fill-in and restore locale parity ([#551](https://github.com/AprilNEA/OpenLogi/pull/551))
- *(hidpp)* retry lost feature-table reads during enumeration ([#469](https://github.com/AprilNEA/OpenLogi/pull/469))
- *(gui,assets)* fit the Keys tab to legacy keyboard assets (G513) ([#544](https://github.com/AprilNEA/OpenLogi/pull/544))

## [0.6.24] - 2026-08-10

### Added

- *(hid)* recognize Lightspeed receiver (046d:c539) as Unifying-compatible ([#510](https://github.com/AprilNEA/OpenLogi/pull/510))
- add function key remapper ([#344](https://github.com/AprilNEA/OpenLogi/pull/344))
- *(hid)* add standalone Litra light support ([#513](https://github.com/AprilNEA/OpenLogi/pull/513))
- keyboard F-row key remapping and fn-lock over HID++ ([#395](https://github.com/AprilNEA/OpenLogi/pull/395))
- *(hook)* Wayland frontmost-window backends (wlroots + GNOME Shell) ([#191](https://github.com/AprilNEA/OpenLogi/pull/191))
- *(camera)* add Logitech webcam support ([#531](https://github.com/AprilNEA/OpenLogi/pull/531))
- *(backlight)* support HID++ 0x1982 ([#470](https://github.com/AprilNEA/OpenLogi/pull/470))
- *(battery)* support legacy 0x1000 BatteryStatus and its charging quirk ([#312](https://github.com/AprilNEA/OpenLogi/pull/312))

### Fixed

- *(agent-core)* retry volatile DPI re-apply on cold boot ([#449](https://github.com/AprilNEA/OpenLogi/pull/449))
- *(agent)* prefer online device for input capture ([#453](https://github.com/AprilNEA/OpenLogi/pull/453))
- *(hidpp)* keep events when a field carries an unknown enum value ([#432](https://github.com/AprilNEA/OpenLogi/pull/432))
- *(agent)* rearm control capture after device reconnect ([#450](https://github.com/AprilNEA/OpenLogi/pull/450))
- *(linux)* grant uaccess on Logitech input event nodes ([#530](https://github.com/AprilNEA/OpenLogi/pull/530))
- *(agent)* reapply volatile settings after macOS resume ([#506](https://github.com/AprilNEA/OpenLogi/pull/506))
- *(hook)* never wedge system pointer input ([#534](https://github.com/AprilNEA/OpenLogi/pull/534))
- *(agent)* route hardware operations through inventory channels ([#532](https://github.com/AprilNEA/OpenLogi/pull/532))
- *(agent)* reuse inventory channels for input capture ([#522](https://github.com/AprilNEA/OpenLogi/pull/522))
- *(i18n)* complete Crowdin synchronization ([#508](https://github.com/AprilNEA/OpenLogi/pull/508))

## [0.6.23](https://github.com/AprilNEA/OpenLogi/compare/openlogi-core-v0.6.22...openlogi-core-v0.6.23) - 2026-08-02

### Fixed

- *(hook)* grab only relative pointer devices, never touchpads or pointing sticks ([#401](https://github.com/AprilNEA/OpenLogi/pull/401))

## [0.6.22](https://github.com/AprilNEA/OpenLogi/compare/openlogi-core-v0.6.21...openlogi-core-v0.6.22) - 2026-07-21

### Added

- *(gui)* add asset source selector

### Fixed

- *(gui)* label the official asset source as OpenLogi

### Other

- *(core)* describe selected asset source

## [0.6.21](https://github.com/AprilNEA/OpenLogi/compare/openlogi-core-v0.6.20...openlogi-core-v0.6.21) - 2026-07-19

### Added

- *(hid)* add native wheel resolution control

### Fixed

- *(hid)* make one-shot enumerate retry transport-agnostic so Unifying partial drains recover ([#287](https://github.com/AprilNEA/OpenLogi/pull/287))

### Other

- *(core)* add hires_wheel to the inventory equality test helper ([#417](https://github.com/AprilNEA/OpenLogi/pull/417))

## [0.6.20](https://github.com/AprilNEA/OpenLogi/compare/openlogi-core-v0.6.19...openlogi-core-v0.6.20) - 2026-07-18

### Fixed

- *(core)* preserve hash-prefixed lighting colors
- *(core,gui,agent,cli)* validate the lighting color once as a typed Rgb
- *(smartshift)* stop runaway free-spin scroll and control snap-back ([#333](https://github.com/AprilNEA/OpenLogi/pull/333))

### Other

- *(core)* document the remaining public items and deny missing_docs
- *(core)* move the swipe-gesture machinery to binding/swipe.rs
- *(core)* persist the config through atomic-write-file
- *(agent,core)* resolve the LaunchAgents path via core paths
- replace assert!(matches!(…)) with std assert_matches
- *(core)* split config.rs into settings and device submodules
- *(core)* drop fs4 in favor of std File::try_lock

## [0.6.19](https://github.com/AprilNEA/OpenLogi/compare/openlogi-core-v0.6.18...openlogi-core-v0.6.19) - 2026-07-04

### Added

- *(windows)* notification-area tray icon for the agent ([#347](https://github.com/AprilNEA/OpenLogi/pull/347))
- *(windows)* bundle and package the background agent ([#347](https://github.com/AprilNEA/OpenLogi/pull/347))

## [0.6.18](https://github.com/AprilNEA/OpenLogi/compare/openlogi-core-v0.6.17...openlogi-core-v0.6.18) - 2026-06-29

### Added

- *(hidpp)* add typed reprog controls support

### Other

- Clarify MX Master 4 gesture control semantics ([#325](https://github.com/AprilNEA/OpenLogi/pull/325))

## [0.6.17](https://github.com/AprilNEA/OpenLogi/compare/openlogi-core-v0.6.16...openlogi-core-v0.6.17) - 2026-06-24

### Added

- add Capture Region to Clipboard button action ([#296](https://github.com/AprilNEA/OpenLogi/pull/296))

## [0.6.16](https://github.com/AprilNEA/OpenLogi/compare/openlogi-core-v0.6.15...openlogi-core-v0.6.16) - 2026-06-22

### Fixed

- *(scroll)* support per-device inversion

### Other

- *(scroll)* require native hidpp inversion
- *(config)* key settings by physical device
- *(infra)* use crates for paths and language matching

## [0.6.15](https://github.com/AprilNEA/OpenLogi/compare/openlogi-core-v0.6.14...openlogi-core-v0.6.15) - 2026-06-21

### Added

- *(scroll)* per-device inverted scrolling ([#126](https://github.com/AprilNEA/OpenLogi/pull/126))

## [0.6.14](https://github.com/AprilNEA/OpenLogi/compare/openlogi-core-v0.6.13...openlogi-core-v0.6.14) - 2026-06-15

### Fixed

- *(hid)* solid keyboard colour via 0x8070 effect ([#205](https://github.com/AprilNEA/OpenLogi/pull/205))

### Other

- *(core)* extract the OS input-injection layer into openlogi-inject ([#240](https://github.com/AprilNEA/OpenLogi/pull/240))

## [0.6.13](https://github.com/AprilNEA/OpenLogi/compare/openlogi-hidpp-v0.6.12...openlogi-hidpp-v0.6.13) - 2026-06-15

### Other

- *(hidpp)* address review — multi-impl macro arm + 4-bit function guard
- *(hidpp)* fold per-feature request framing into FeatureEndpoint
- *(hidpp)* express the feature registry as a data macro

## [0.6.12](https://github.com/AprilNEA/OpenLogi/compare/openlogi-core-v0.6.11...openlogi-core-v0.6.12) - 2026-06-13

### Fixed

- *(gui)* keep asleep devices and their panels in the device list
- *(agent)* persist DPI/SmartShift per device and reapply volatile settings on reconnect

## [0.6.11](https://github.com/AprilNEA/OpenLogi/compare/openlogi-hid-v0.6.10...openlogi-hid-v0.6.11) - 2026-06-13

### Fixed

- *(hid)* replay a node's last inventory through transient probe failures ([#222](https://github.com/AprilNEA/OpenLogi/pull/222))

## [0.6.10](https://github.com/AprilNEA/OpenLogi/compare/openlogi-core-v0.6.9...openlogi-core-v0.6.10) - 2026-06-13

### Added

- *(config)* add auto_download_assets app setting

### Fixed

- *(gui)* keep the diagnostics report truthful across agent restarts ([#230](https://github.com/AprilNEA/OpenLogi/pull/230))

## [0.6.9](https://github.com/AprilNEA/OpenLogi/compare/openlogi-core-v0.6.8...openlogi-core-v0.6.9) - 2026-06-12

### Added

- *(gui)* add a Copy Diagnostics button to the About window ([#206](https://github.com/AprilNEA/OpenLogi/pull/206))

## [0.6.8](https://github.com/AprilNEA/OpenLogi/compare/openlogi-core-v0.6.7...openlogi-core-v0.6.8) - 2026-06-12

### Added

- *(linux)* launch_at_login + input device access permission check ([#172](https://github.com/AprilNEA/OpenLogi/pull/172))
- add mouse button 4 and 5 options ([#96](https://github.com/AprilNEA/OpenLogi/pull/96))

## [0.6.7](https://github.com/AprilNEA/OpenLogi/compare/openlogi-core-v0.6.6...openlogi-core-v0.6.7) - 2026-06-12

### Fixed

- *(core)* post macOS volume and media keys as NX system-defined events ([#184](https://github.com/AprilNEA/OpenLogi/pull/184))

### Other

- *(ipc)* pin the wire format with golden bytes and mark wire types

## [0.6.6](https://github.com/AprilNEA/OpenLogi/compare/openlogi-hidpp-v0.6.5...openlogi-hidpp-v0.6.6) - 2026-06-10

### Fixed

- *(hidpp)* bound device-controlled name lengths in Bolt parsing ([#200](https://github.com/AprilNEA/OpenLogi/pull/200))

## [0.6.5](https://github.com/AprilNEA/OpenLogi/compare/openlogi-core-v0.6.4...openlogi-core-v0.6.5) - 2026-06-10

### Other

- collapse nested ifs flagged by current stable clippy ([#197](https://github.com/AprilNEA/OpenLogi/pull/197))

## [0.6.4](https://github.com/AprilNEA/OpenLogi/compare/openlogi-core-v0.6.3...openlogi-core-v0.6.4) - 2026-06-10

### Added

- *(core)* complete the macOS->Windows CustomShortcut keycode map
- *(windows)* native input + HID++ leaf support
- *(openlogi-gui)* expand UI to 19 fully-translated locales ([#24](https://github.com/AprilNEA/OpenLogi/pull/24))
- *(gui)* glow keyboard card in lighting colour ([#185](https://github.com/AprilNEA/OpenLogi/pull/185))

## [0.6.3](https://github.com/AprilNEA/OpenLogi/compare/openlogi-core-v0.6.2...openlogi-core-v0.6.3) - 2026-06-09

### Added

- *(core)* unify button + gesture bindings into one Binding map

### Fixed

- *(core)* harden gesture Binding defaults, migration, and projection

## [0.6.2](https://github.com/AprilNEA/OpenLogi/compare/v0.6.1...v0.6.2) - 2026-06-08

### Added

- *(i18n)* integrate Crowdin localization workflow ([#174](https://github.com/AprilNEA/OpenLogi/pull/174))

### Other

- switch release notes generation to Codex ([#177](https://github.com/AprilNEA/OpenLogi/pull/177))
- add code of conduct

## [0.6.1](https://github.com/AprilNEA/OpenLogi/compare/openlogi-cli-v0.6.0...openlogi-cli-v0.6.1) - 2026-06-08

### Fixed

- *(cli)* diag selects a device that exposes the feature under test ([#150](https://github.com/AprilNEA/OpenLogi/pull/150))

## [0.6.0](https://github.com/AprilNEA/OpenLogi/compare/openlogi-core-v0.5.3...openlogi-core-v0.6.0) - 2026-06-07

### Added

- *(agent)* tarpc IPC server backed by the orchestrator + device I/O
- *(agent)* define tarpc IPC service contract + serde-derive wire types

### Fixed

- *(agent)* give the agent its own single-instance lock

### Other

- Merge origin/master into feat/agent-daemon-split

## [0.5.3](https://github.com/AprilNEA/OpenLogi/compare/openlogi-core-v0.5.2...openlogi-core-v0.5.3) - 2026-06-06

### Fixed

- *(gui)* prefer asset-registry kind + harden device-kind classification

### Other

- gate config panels on HID++ capabilities, not device kind

## [0.5.2](https://github.com/AprilNEA/OpenLogi/compare/openlogi-core-v0.5.1...openlogi-core-v0.5.2) - 2026-06-05

### Added

- *(core)* LockScreen and media actions via D-Bus on Linux
- *(core)* expose action_device_path for evtest attachment
- *(core)* implement Action::execute on Linux via uinput
- enable Thumb Wheel Up/Down mapping, "Do Nothing" action, and native scroll sensitivity ([#125](https://github.com/AprilNEA/OpenLogi/pull/125))

### Fixed

- *(core)* fmt + clarify mpris fallback log on the Linux D-Bus code
- *(core)* address PR #124 review comments
- *(core)* drop unused REL_X/REL_Y from the action uinput device
- *(core)* cover Action::None in execute_linux
- *(core)* address PR review comments
- *(core)* use enumerate_dev_nodes_blocking for correct event path
- *(core)* address code review findings

### Other

- run clippy on Windows instead of bare cargo check ([#146](https://github.com/AprilNEA/OpenLogi/pull/146))
- *(core)* simplify D-Bus helpers and add -v flag to inject_action
- *(core)* simplify inject_action parsing, guard --delay
- *(core)* extract KEY_CAPABILITIES const, drop too_many_lines allow
- *(core)* note LockScreen Linux limitation and D-Bus follow-up
- *(core)* note Ctrl+Shift+Z vs Ctrl+Y redo shortcut choice on Linux
- *(core)* clarify scroll unit difference between post_horizontal_scroll and HorizontalScroll* actions
- *(core)* simplify Linux execute helpers and doc fixes
- *(core)* add vk_mapping tests and inject_action example

## [0.5.1](https://github.com/AprilNEA/OpenLogi/compare/openlogi-assets-v0.5.0...openlogi-assets-v0.5.1) - 2026-06-05

### Fixed

- *(assets)* match devices against every model id a depot lists

### Other

- *(assets)* lock the index.json modelIds schema contract

## [0.5.0](https://github.com/AprilNEA/OpenLogi/compare/openlogi-core-v0.4.1...openlogi-core-v0.5.0) - 2026-06-05

### Added

- add wired G-series keyboard RGB control ([#29](https://github.com/AprilNEA/OpenLogi/pull/29))

## [0.4.1](https://github.com/AprilNEA/OpenLogi/compare/openlogi-v0.4.0...openlogi-v0.4.1) - 2026-06-03

### Added

- *(gui)* refine device gallery worktree changes
- *(nix)* wire passthru.updateScript for nix-update / autobump
- *(nix)* add nixpkgs package + flake; commit the prebuilt app icon

### Other

- route issue-chooser questions to GitHub Discussions
- update Telegram invite link to the new channel
- *(release)* disable homebrew-tap dispatch (openlogi moved to homebrew-cask) ([#105](https://github.com/AprilNEA/OpenLogi/pull/105))
- add GitHub issue form templates ([#102](https://github.com/AprilNEA/OpenLogi/pull/102))
- configure release-plz branch prefix

## [0.4.0](https://github.com/AprilNEA/OpenLogi/compare/openlogi-core-v0.3.4...openlogi-core-v0.4.0) - 2026-06-02

### Added

- *(i18n)* add zh-TW (Traditional Chinese, Taiwan) locale ([#57](https://github.com/AprilNEA/OpenLogi/pull/57))

## [0.3.4](https://github.com/AprilNEA/OpenLogi/compare/openlogi-hidpp-v0.3.3...openlogi-hidpp-v0.3.4) - 2026-06-01

### Added

- *(openlogi-hidpp)* vendor the hidpp 0.3 fork from lus/logy

### Fixed

- address /code-review findings (write timeouts, scanning fallback, asset sync, CoreBluetooth safety)

### Other

- *(hidpp)* up-convert short→long inside the channel for long-only BLE

## [0.3.3](https://github.com/AprilNEA/OpenLogi/compare/openlogi-assets-v0.3.2...openlogi-assets-v0.3.3) - 2026-06-01

### Fixed

- *(assets)* match devices by displayName when no PID lookup hits

## [0.3.2](https://github.com/AprilNEA/OpenLogi/compare/v0.3.1...v0.3.2) - 2026-06-01

### Other

- simplify format

## [0.3.1](https://github.com/AprilNEA/OpenLogi/compare/v0.3.0...v0.3.1) - 2026-06-01

### Added

- *(updater)* use static R2 manifest ([#43](https://github.com/AprilNEA/OpenLogi/pull/43))

## [0.3.0](https://github.com/AprilNEA/OpenLogi/compare/openlogi-core-v0.2.0...openlogi-core-v0.3.0) - 2026-06-01

### Added

- *(openlogi-gui)* add Russian localization and language select ([#38](https://github.com/AprilNEA/OpenLogi/pull/38))

### Fixed

- *(gui)* stabilize device tab ordering ([#37](https://github.com/AprilNEA/OpenLogi/pull/37))

## [0.2.0](https://github.com/AprilNEA/OpenLogi/compare/openlogi-hid-v0.1.4...openlogi-hid-v0.2.0) - 2026-05-31

### Added

- *(openlogi-hid)* route HID++ writes to directly-attached devices ([#5](https://github.com/AprilNEA/OpenLogi/pull/5))

## [0.1.4](https://github.com/AprilNEA/OpenLogi/compare/v0.1.3...v0.1.4) - 2026-05-31

### Other

- update workflow actions for Node 24
- *(release-plz)* fail loudly when a release silently stalls

## [0.1.3](https://github.com/AprilNEA/OpenLogi/compare/v0.1.2...v0.1.3) - 2026-05-31

### Added

- macOS menu-bar (tray) app: lives in the menu bar with the interactive mouse diagram, a mappable gesture-button hotspot, and live Open / Quit
- Dynamic Dock + menu-bar presence — full window with the app menu when open, tray-only once the window is closed; optional silent start-minimized on login
- "Show in menu bar" setting to keep OpenLogi in the menu bar, or run it as an ordinary Dock app instead
- ⌘W closes the focused window

### Fixed

- Use the real Xcode toolchain for GUI builds and build the installer DMG correctly

## [0.1.2](https://github.com/AprilNEA/OpenLogi/compare/v0.1.1...v0.1.2) - 2026-05-31

### Added

- Check for Updates in the About window, backed by the gpui-updater crate
- One opt-in update check on launch, with a first-run prompt to enable it
- Live download progress, and a clickable version that links to its GitHub release

## [0.1.1](https://github.com/AprilNEA/OpenLogi/compare/v0.1.0...v0.1.1) - 2026-05-30

### Other

- *(release-plz)* write a single root changelog, not one per crate
- *(release-plz)* load CARGO_REGISTRY_TOKEN from 1Password
