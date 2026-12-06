//! Bundled assets: the kit's default icons plus the extra Lucide icons Weft uses.

use std::borrow::Cow;

use gpui_kit::{AssetSource, Result, SharedString};

gpui_kit::assets::icon_assets!(
    pub ExtraIcons,
    [
        ZoomIn,
        ZoomOut,
        Scan,
        ChevronsLeft,
        ChevronsRight,
        ArrowLeftToLine,
        ArrowRightToLine,
        StepBack,
        StepForward,
        Flag,
        MapPin,
        Pencil,
        AudioWaveform,
        Activity,
        ListTree,
        Binary,
        Save,
        Trash,
        GripVertical,
        Clock,
        Crosshair,
        Ruler,
        MoveHorizontal,
        Palette,
        FolderOpen,
        ShieldAlert,
        ShieldCheck
    ]
);

pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Some(bytes) = ExtraIcons.load(path)? {
            return Ok(Some(bytes));
        }
        gpui_kit::assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut paths = gpui_kit::assets::Assets.list(path)?;
        paths.extend(ExtraIcons.list(path)?);
        paths.sort();
        paths.dedup();
        Ok(paths)
    }
}
