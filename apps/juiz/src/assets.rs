use std::borrow::Cow;

use anyhow::Result;
use gpui_kit::*;

/// Icons Juiz adds to the component library's set, from Lucide (see `assets/icons/LICENSE-LUCIDE`).
const ICONS: &[(&str, &[u8])] = &[
    ("icons/arrow-down-up.svg", include_bytes!("../assets/icons/arrow-down-up.svg")),
    ("icons/braces.svg", include_bytes!("../assets/icons/braces.svg")),
    ("icons/cable.svg", include_bytes!("../assets/icons/cable.svg")),
    ("icons/circle-dot.svg", include_bytes!("../assets/icons/circle-dot.svg")),
    ("icons/clock-arrow-up.svg", include_bytes!("../assets/icons/clock-arrow-up.svg")),
    ("icons/clock.svg", include_bytes!("../assets/icons/clock.svg")),
    ("icons/code.svg", include_bytes!("../assets/icons/code.svg")),
    ("icons/columns-2.svg", include_bytes!("../assets/icons/columns-2.svg")),
    ("icons/database.svg", include_bytes!("../assets/icons/database.svg")),
    ("icons/eraser.svg", include_bytes!("../assets/icons/eraser.svg")),
    ("icons/file-code.svg", include_bytes!("../assets/icons/file-code.svg")),
    ("icons/funnel.svg", include_bytes!("../assets/icons/funnel.svg")),
    ("icons/key-round.svg", include_bytes!("../assets/icons/key-round.svg")),
    ("icons/layers.svg", include_bytes!("../assets/icons/layers.svg")),
    ("icons/list-filter.svg", include_bytes!("../assets/icons/list-filter.svg")),
    ("icons/list-tree.svg", include_bytes!("../assets/icons/list-tree.svg")),
    ("icons/list.svg", include_bytes!("../assets/icons/list.svg")),
    ("icons/lock-open.svg", include_bytes!("../assets/icons/lock-open.svg")),
    ("icons/lock.svg", include_bytes!("../assets/icons/lock.svg")),
    ("icons/plug.svg", include_bytes!("../assets/icons/plug.svg")),
    ("icons/rows-3.svg", include_bytes!("../assets/icons/rows-3.svg")),
    ("icons/save.svg", include_bytes!("../assets/icons/save.svg")),
    ("icons/server.svg", include_bytes!("../assets/icons/server.svg")),
    ("icons/sheet.svg", include_bytes!("../assets/icons/sheet.svg")),
    ("icons/shield-check.svg", include_bytes!("../assets/icons/shield-check.svg")),
    ("icons/shield-lock.svg", include_bytes!("../assets/icons/shield-lock.svg")),
    ("icons/shield-off.svg", include_bytes!("../assets/icons/shield-off.svg")),
    ("icons/shield.svg", include_bytes!("../assets/icons/shield.svg")),
    ("icons/square-split-horizontal.svg", include_bytes!("../assets/icons/square-split-horizontal.svg")),
    ("icons/table-2.svg", include_bytes!("../assets/icons/table-2.svg")),
    ("icons/table-properties.svg", include_bytes!("../assets/icons/table-properties.svg")),
    ("icons/tag.svg", include_bytes!("../assets/icons/tag.svg")),
    ("icons/unplug.svg", include_bytes!("../assets/icons/unplug.svg")),
    ("icons/wifi-off.svg", include_bytes!("../assets/icons/wifi-off.svg")),
    ("icons/workflow.svg", include_bytes!("../assets/icons/workflow.svg")),
    ("icons/folder-plus.svg", include_bytes!("../assets/icons/folder-plus.svg")),
    ("icons/pencil.svg", include_bytes!("../assets/icons/pencil.svg")),
    ("icons/pin.svg", include_bytes!("../assets/icons/pin.svg")),
    ("icons/laptop.svg", include_bytes!("../assets/icons/laptop.svg")),
    ("icons/cloud.svg", include_bytes!("../assets/icons/cloud.svg")),
    ("icons/settings.svg", include_bytes!("../assets/icons/settings.svg")),
    ("icons/command.svg", include_bytes!("../assets/icons/command.svg")),
];

/// The component library's assets, with Juiz's own icons on top.
pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Some((_, bytes)) = ICONS.iter().find(|(name, _)| *name == path) {
            return Ok(Some(Cow::Borrowed(bytes)));
        }
        gpui_kit::assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut names = gpui_kit::assets::Assets.list(path)?;
        names.extend(ICONS.iter().filter(|(name, _)| name.starts_with(path)).map(|(name, _)| SharedString::from(*name)));
        Ok(names)
    }
}

/// Names an icon file of Juiz's own set, such as `database` for `icons/database.svg`.
pub fn icon(name: &str) -> SharedString {
    SharedString::from(format!("icons/{name}.svg"))
}
