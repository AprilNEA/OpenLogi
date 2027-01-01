//! Thin `objc2` wrappers over the macOS `NSStatusItem` / `NSMenu` primitives,
//! used by [`crate::tray`] to host the menu-bar item from the headless agent.
//!
//! Ownership is a value: every object is a [`Retained<T>`] that releases on
//! `Drop`, so a leak like issue #99's `CFString` can't be written.

#![expect(
    unsafe_code,
    reason = "wrap the private host getter, action selectors, weak targets and text attributes"
)]

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, Sel};
use objc2::{AnyThread, ClassType, MainThreadMarker, MainThreadOnly, Message, msg_send, sel};
use objc2_app_kit::{
    NSAlert, NSAlertFirstButtonReturn, NSAlertStyle, NSAttributedStringAttachmentConveniences,
    NSAttributedStringNSStringDrawing, NSBezierPath, NSButton, NSColor, NSCompositingOperation,
    NSFont, NSFontAttributeName, NSForegroundColorAttributeName, NSGraphicsContext, NSImage,
    NSImageSymbolConfiguration, NSMenu, NSMenuItem, NSMutableParagraphStyle, NSParagraphStyle,
    NSParagraphStyleAttributeName, NSStatusBar, NSStatusItem, NSTextAlignment, NSTextAttachment,
    NSTextTab,
};
use objc2_foundation::{
    NSArray, NSAttributedString, NSAttributedStringKey, NSCopying, NSData, NSDictionary,
    NSMutableAttributedString, NSPoint, NSRect, NSSize, NSString,
};
use rust_i18n::t;

/// `NSVariableStatusItemLength`.
const VARIABLE_LENGTH: f64 = -1.0;

pub(crate) fn create_status_item(menu: &NSMenu) -> Retained<NSStatusItem> {
    let item = NSStatusBar::systemStatusBar().statusItemWithLength(VARIABLE_LENGTH);
    item.setMenu(Some(menu));
    item
}

/// Dropping the last [`Retained`] alone would not remove it: the status bar
/// keeps its own reference.
pub(crate) fn remove_status_item(item: &NSStatusItem) {
    NSStatusBar::systemStatusBar().removeStatusItem(item);
}

/// A menu bar manager can move a hosted item offscreen. Only a verified zero
/// host ID distinguishes that case from a missing Control Center window.
pub(crate) fn missing_host(item: &NSStatusItem, mtm: MainThreadMarker) -> bool {
    if !item.isVisible() {
        return false;
    }
    let Some(window) = item.button(mtm).and_then(|button| button.window()) else {
        return false;
    };
    if window.screen().is_some()
        || item
            .class()
            .verify_sel::<(), i64>(sel!(hostWindowID))
            .is_err()
    {
        return false;
    }
    // SAFETY: The concrete AppKit class implements this no-argument getter
    // with a signed 64-bit return type, verified above even in release builds.
    let host: i64 = unsafe { msg_send![item, hostWindowID] };
    host == 0
}

/// Ask the user to check the system setting. The host ID cannot tell us the
/// user's choice, and changing the setting may leave the old item unhosted.
pub(crate) fn confirm_retry(mtm: MainThreadMarker, open_settings: Sel, target: &AnyObject) -> bool {
    let alert = NSAlert::new(mtm);
    alert.setAlertStyle(NSAlertStyle::Informational);
    alert.setMessageText(&NSString::from_str(&t!("tray.icon_missing")));
    alert.setInformativeText(&NSString::from_str(&t!("tray.check_menu_bar")));
    // An accessory opens Settings without ending the modal session.
    // SAFETY: The caller supplies MenuTarget's single-sender action and
    // keeps the target alive until runModal returns.
    let settings = unsafe {
        NSButton::buttonWithTitle_target_action(
            &NSString::from_str(&t!("tray.open_menu_bar_settings")),
            Some(target),
            Some(open_settings),
            mtm,
        )
    };
    settings.sizeToFit();
    alert.setAccessoryView(Some(&settings));
    alert.addButtonWithTitle(&NSString::from_str(&t!("common.try_again")));
    alert
        .addButtonWithTitle(&NSString::from_str(&t!("common.cancel")))
        .setKeyEquivalent(&NSString::from_str("\u{1b}"));
    alert.runModal() == NSAlertFirstButtonReturn
}

/// AppKit auto-enabling is off because the agent manages item state itself.
pub(crate) fn new_menu(mtm: MainThreadMarker) -> Retained<NSMenu> {
    let menu = NSMenu::new(mtm);
    menu.setAutoenablesItems(false);
    menu
}

/// `target` is stored as a *weak* reference by AppKit, so the caller must keep
/// it alive for as long as the item can be clicked (the tray holds the
/// `Retained` target for the app's lifetime).
///
/// `key` is the key-equivalent string (e.g. `"m"` for ⌘M); pass `""` for none.
/// The default modifier mask is ⌘ (Command).
pub(crate) fn new_action_item(
    mtm: MainThreadMarker,
    title: &str,
    action: Sel,
    target: &AnyObject,
    key: &str,
) -> Retained<NSMenuItem> {
    // SAFETY: `initWithTitle:action:keyEquivalent:` is NSMenuItem's designated
    // initializer; the two `NSString`s outlive the call and `action` is a
    // selector `target` responds to (wired up by `setTarget:` below).
    let item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            &NSString::from_str(title),
            Some(action),
            &NSString::from_str(key),
        )
    };
    // SAFETY: `target` is a live Objective-C object that responds to `action`.
    // NSMenuItem keeps only a weak reference, so the caller retains `target`
    // (see the doc comment) — there is no dangling-target window.
    unsafe { item.setTarget(Some(target)) };
    item
}

/// AppKit convention: the status bar is ~22pt tall, leaving ~18pt for the icon.
const STATUS_ICON_POINTS: f64 = 18.0;

const MARK_POINTS: f64 = 6.0;
const MARK_RING_POINTS: f64 = 1.5;

/// The image's logical size is pinned to the fixed menu-bar point size, so
/// macOS scales the bitmap to fit regardless of the PNG's pixel dimensions or
/// DPI metadata. (A single bitmap is scaled, not resolution-selected — crisp
/// @1x/@2x selection would need multiple `NSImageRep`s, overkill for a
/// monochrome template glyph this small.)
///
/// The `attention` dot is drawn into the same template, so the system tints it
/// with the glyph.
pub(crate) fn set_png_icon(
    item: &NSStatusItem,
    mtm: MainThreadMarker,
    png_2x: &[u8],
    attention: bool,
    fallback_title: &str,
) {
    let Some(button) = item.button(mtm) else {
        return;
    };
    let data = NSData::with_bytes(png_2x);
    match NSImage::initWithData(NSImage::alloc(), &data) {
        Some(glyph) => {
            let size = NSSize::new(STATUS_ICON_POINTS, STATUS_ICON_POINTS);
            glyph.setSize(size);
            let image = if attention {
                marked(glyph, size)
            } else {
                glyph
            };
            image.setTemplate(true);
            button.setImage(Some(&image));
        }
        None => button.setTitle(&NSString::from_str(fallback_title)),
    }
}

/// Drawn on demand, so it stays sharp at any scale.
fn marked(glyph: Retained<NSImage>, size: NSSize) -> Retained<NSImage> {
    let draw = RcBlock::new(move |rect: NSRect| {
        glyph.drawInRect(rect);
        let mark = NSRect::new(
            NSPoint::new(size.width - MARK_POINTS, size.height - MARK_POINTS),
            NSSize::new(MARK_POINTS, MARK_POINTS),
        );
        let ring = NSRect::new(
            NSPoint::new(
                mark.origin.x - MARK_RING_POINTS,
                mark.origin.y - MARK_RING_POINTS,
            ),
            NSSize::new(
                MARK_POINTS + 2.0 * MARK_RING_POINTS,
                MARK_POINTS + 2.0 * MARK_RING_POINTS,
            ),
        );
        if let Some(context) = NSGraphicsContext::currentContext() {
            context.setCompositingOperation(NSCompositingOperation::Clear);
            NSBezierPath::bezierPathWithOvalInRect(ring).fill();
            context.setCompositingOperation(NSCompositingOperation::SourceOver);
        }
        NSColor::blackColor().setFill();
        NSBezierPath::bezierPathWithOvalInRect(mark).fill();
        Bool::YES
    });
    NSImage::imageWithSize_flipped_drawingHandler(size, false, &draw)
}

pub(crate) fn info_item(mtm: MainThreadMarker, title: &str) -> Retained<NSMenuItem> {
    let item = NSMenuItem::new(mtm);
    item.setTitle(&NSString::from_str(title));
    item.setEnabled(false);
    item
}

/// AppKit has its own header only from macOS 14.
pub(crate) fn section_header(mtm: MainThreadMarker, title: &str) -> Retained<NSMenuItem> {
    if NSMenuItem::class()
        .class_method(sel!(sectionHeaderWithTitle:))
        .is_some()
    {
        NSMenuItem::sectionHeaderWithTitle(&NSString::from_str(title), mtm)
    } else {
        info_item(mtm, title)
    }
}

/// `description` is for VoiceOver: `None` for a symbol that only decorates its
/// item's title. Returns `None` on a macOS too old to have the symbol.
pub(crate) fn symbol(name: &str, description: Option<&str>) -> Option<Retained<NSImage>> {
    NSImage::imageWithSystemSymbolName_accessibilityDescription(
        &NSString::from_str(name),
        description.map(NSString::from_str).as_deref(),
    )
}

pub(crate) fn tinted(symbol: &NSImage, colors: &[&NSColor]) -> Retained<NSImage> {
    let configuration =
        NSImageSymbolConfiguration::configurationWithPaletteColors(&NSArray::from_slice(colors));
    symbol
        .imageWithSymbolConfiguration(&configuration)
        .unwrap_or_else(|| symbol.copy())
}

pub(crate) struct Trailing {
    glyph: Option<Retained<NSImage>>,
    text: String,
}

impl Trailing {
    pub(crate) fn text(text: impl Into<String>) -> Self {
        Self {
            glyph: None,
            text: text.into(),
        }
    }

    pub(crate) fn glyph(glyph: Option<Retained<NSImage>>, text: impl Into<String>) -> Self {
        Self {
            glyph,
            text: text.into(),
        }
    }

    fn width(&self, font: &NSFont) -> f64 {
        let glyph = self
            .glyph
            .as_ref()
            .map_or(0.0, |glyph| glyph.size().width + GLYPH_GAP);
        glyph + text_width(&self.text, font)
    }
}

/// In points.
const TRAILING_GAP: f64 = 24.0;
const GLYPH_GAP: f64 = 4.0;

/// The titles are set together, once the widest is known, so the trailing parts
/// line up on one right edge.
#[derive(Default)]
pub(crate) struct TrailingTitles(Vec<(Retained<NSMenuItem>, String, Trailing)>);

impl TrailingTitles {
    pub(crate) fn push(&mut self, item: &NSMenuItem, title: String, trailing: Trailing) {
        self.0.push((item.retain(), title, trailing));
    }

    pub(crate) fn apply(self) {
        let font = menu_font();
        let tab = self
            .0
            .iter()
            .map(|(_, title, trailing)| {
                text_width(title, &font) + TRAILING_GAP + trailing.width(&font)
            })
            .fold(0.0, f64::max);
        let paragraph = NSMutableParagraphStyle::new();
        // SAFETY: the options dictionary is empty, so its generic types hold
        // trivially.
        let tab_stop = unsafe {
            NSTextTab::initWithTextAlignment_location_options(
                NSTextTab::alloc(),
                NSTextAlignment::Right,
                tab,
                &NSDictionary::new(),
            )
        };
        paragraph.setTabStops(Some(&NSArray::from_retained_slice(&[tab_stop])));
        let label = attributes(&font, &paragraph, None);
        let secondary = NSColor::secondaryLabelColor();
        let detail = attributes(&font, &paragraph, Some(&secondary));
        for (item, title, trailing) in self.0 {
            let text = NSMutableAttributedString::new();
            text.appendAttributedString(&attributed(&format!("{title}\t"), &label));
            if let Some(glyph) = &trailing.glyph {
                let attachment = NSTextAttachment::new();
                attachment.setImage(Some(glyph));
                let size = glyph.size();
                // Centre the glyph on the text's capitals rather than sitting
                // it on the baseline.
                attachment.setBounds(NSRect::new(
                    NSPoint::new(0.0, (font.capHeight() - size.height) / 2.0),
                    size,
                ));
                // SAFETY: `detail` maps each key to the type AppKit documents
                // for it (`attributes`).
                let glyph = unsafe {
                    NSAttributedString::attributedStringWithAttachment_attributes(
                        &attachment,
                        &detail,
                    )
                };
                text.appendAttributedString(&glyph);
                text.appendAttributedString(&attributed(" ", &detail));
            }
            text.appendAttributedString(&attributed(&trailing.text, &detail));
            item.setAttributedTitle(Some(&text));
        }
    }
}

fn menu_font() -> Retained<NSFont> {
    // Size 0 asks for the menu's standard size.
    NSFont::menuFontOfSize(0.0)
}

fn text_width(text: &str, font: &NSFont) -> f64 {
    let paragraph = NSParagraphStyle::defaultParagraphStyle();
    attributed(text, &attributes(font, &paragraph, None))
        .size()
        .width
}

type Attributes = NSDictionary<NSAttributedStringKey, AnyObject>;

/// Each key maps to the type AppKit documents for it, which is what the
/// `unsafe` calls taking these attributes rely on.
fn attributes(
    font: &NSFont,
    paragraph: &NSParagraphStyle,
    color: Option<&NSColor>,
) -> Retained<Attributes> {
    // SAFETY: AppKit exports each key as an immutable process-lifetime
    // constant.
    let (font_key, paragraph_key, color_key) = unsafe {
        (
            NSFontAttributeName,
            NSParagraphStyleAttributeName,
            NSForegroundColorAttributeName,
        )
    };
    let mut keys = vec![font_key, paragraph_key];
    let mut values: Vec<&AnyObject> = vec![font.as_ref(), paragraph.as_ref()];
    if let Some(color) = color {
        keys.push(color_key);
        values.push(color.as_ref());
    }
    NSDictionary::from_slices(&keys, &values)
}

fn attributed(text: &str, attributes: &Attributes) -> Retained<NSAttributedString> {
    // SAFETY: `attributes` maps each key to the type AppKit documents for it
    // (`attributes`).
    unsafe { NSAttributedString::new_with_attributes(&NSString::from_str(text), attributes) }
}

pub(crate) fn add_separator(menu: &NSMenu, mtm: MainThreadMarker) {
    menu.addItem(&NSMenuItem::separatorItem(mtm));
}
