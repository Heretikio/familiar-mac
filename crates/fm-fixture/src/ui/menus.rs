//! The fixture's main menu: nested submenus, a disabled item, items with
//! shortcuts, and a dynamic submenu rebuilt each time it opens (DESIGN 15.2).
//! The fixture is an accessory app, so the menu bar is only on screen with
//! `--menu-bar`; the menus exist either way.

use objc2::rc::Retained;
use objc2::{MainThreadMarker, MainThreadOnly, msg_send, sel};
use objc2_app_kit::{NSApplication, NSEventModifierFlags, NSMenu, NSMenuItem};
use objc2_foundation::NSString;

use super::with;

#[derive(Default)]
pub struct MenuState {
    /// How many times the dynamic menu was rebuilt.
    pub dynamic_builds: u32,
    pub dynamic: Option<Retained<NSMenu>>,
    pub actions: Option<Retained<NSMenu>>,
}

pub fn set_item_id(item: &NSMenuItem, id: &str) {
    let s = NSString::from_str(id);
    unsafe {
        let _: () = msg_send![item, setIdentifier: &*s];
    }
}

fn item(
    mtm: MainThreadMarker,
    title: &str,
    id: &str,
    key: &str,
    mods: NSEventModifierFlags,
) -> Retained<NSMenuItem> {
    let target = with(|s| s.target.clone());
    let it = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            &NSString::from_str(title),
            Some(sel!(fmAction:)),
            &NSString::from_str(key),
        )
    };
    if !key.is_empty() {
        it.setKeyEquivalentModifierMask(mods);
    }
    unsafe { it.setTarget(Some(&target)) };
    set_item_id(&it, id);
    it
}

fn menu(mtm: MainThreadMarker, title: &str) -> Retained<NSMenu> {
    let m = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str(title));
    m.setAutoenablesItems(false);
    m
}

fn submenu(mtm: MainThreadMarker, parent: &NSMenu, title: &str, child: &NSMenu) {
    let it = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            &NSString::from_str(title),
            None,
            &NSString::from_str(""),
        )
    };
    it.setSubmenu(Some(child));
    parent.addItem(&it);
}

/// Builds and installs the main menu.
pub fn install(mtm: MainThreadMarker) {
    let app = NSApplication::sharedApplication(mtm);
    let bar = menu(mtm, "Main");

    let app_menu = menu(mtm, "Familiar Fixture");
    let quit = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            &NSString::from_str("Quit Familiar Fixture"),
            Some(sel!(terminate:)),
            &NSString::from_str("q"),
        )
    };
    set_item_id(&quit, "menu.quit");
    app_menu.addItem(&quit);
    submenu(mtm, &bar, "Familiar Fixture", &app_menu);

    let cmd = NSEventModifierFlags::Command;
    let actions = menu(mtm, "Actions");
    actions.addItem(&item(
        mtm,
        "Say Hello",
        "menu.hello",
        "h",
        cmd | NSEventModifierFlags::Shift,
    ));
    let nested = menu(mtm, "Nested");
    let deeper = menu(mtm, "Deeper");
    deeper.addItem(&item(
        mtm,
        "Leaf Item",
        "menu.leaf",
        "",
        NSEventModifierFlags::empty(),
    ));
    submenu(mtm, &nested, "Deeper", &deeper);
    nested.addItem(&item(
        mtm,
        "Sibling Item",
        "menu.sibling",
        "",
        NSEventModifierFlags::empty(),
    ));
    submenu(mtm, &actions, "Nested", &nested);
    let disabled = item(
        mtm,
        "Disabled Item",
        "menu.disabled",
        "",
        NSEventModifierFlags::empty(),
    );
    disabled.setEnabled(false);
    actions.addItem(&disabled);
    actions.addItem(&item(
        mtm,
        "Shortcut Item",
        "menu.shortcut",
        "k",
        cmd | NSEventModifierFlags::Option,
    ));
    actions.addItem(&item(
        mtm,
        "Export as PDF\u{2026}",
        "menu.export",
        "",
        NSEventModifierFlags::empty(),
    ));
    let dynamic = menu(mtm, "Dynamic");
    let target = with(|s| s.target.clone());
    dynamic.setDelegate(Some(objc2::runtime::ProtocolObject::from_ref(&*target)));
    submenu(mtm, &actions, "Dynamic", &dynamic);
    submenu(mtm, &bar, "Actions", &actions);

    app.setMainMenu(Some(&bar));
    with(|s| {
        s.menus.dynamic = Some(dynamic.clone());
        s.menus.actions = Some(actions.clone());
    });
    rebuild_dynamic(&dynamic, mtm);
}

/// Rebuilds the dynamic submenu: build `n` has `n` items titled
/// `Generated n.1` ... `Generated n.n` (at most 5).
pub fn rebuild_dynamic(m: &NSMenu, mtm: MainThreadMarker) {
    let n = with(|s| {
        s.menus.dynamic_builds += 1;
        s.menus.dynamic_builds
    });
    m.removeAllItems();
    for (k, title) in dynamic_titles(n).into_iter().enumerate() {
        m.addItem(&item(
            mtm,
            &title,
            &format!("menu.dynamic.{}", k + 1),
            "",
            NSEventModifierFlags::empty(),
        ));
    }
}

pub fn dynamic_titles(build: u32) -> Vec<String> {
    let count = build.clamp(1, 5);
    (1..=count)
        .map(|k| format!("Generated {build}.{k}"))
        .collect()
}

pub fn on_action(id: &str) {
    super::log("menu", Some(id), None);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dynamic_titles_grow_and_cap() {
        assert_eq!(dynamic_titles(1), vec!["Generated 1.1"]);
        assert_eq!(dynamic_titles(3).len(), 3);
        assert_eq!(dynamic_titles(9).len(), 5);
        assert_eq!(dynamic_titles(9)[4], "Generated 9.5");
    }
}
