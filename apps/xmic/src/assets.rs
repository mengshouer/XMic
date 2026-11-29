use gpui::{AssetSource, SharedString};
use std::borrow::Cow;
pub struct Assets;
impl AssetSource for Assets {
    fn load(&self, path: &str) -> anyhow::Result<Option<Cow<'static, [u8]>>> {
        Ok(match path {
            "icons/brand-audio-waveform.svg" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/brand-audio-waveform.svg"
            ))),
            "icons/circle-help.svg" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/circle-help.svg"
            ))),
            "icons/mic-2.svg" => Some(Cow::Borrowed(include_bytes!("../assets/icons/mic-2.svg"))),
            "icons/waves.svg" => Some(Cow::Borrowed(include_bytes!("../assets/icons/waves.svg"))),
            "icons/activity.svg" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/activity.svg"
            ))),
            "icons/arrow-right.svg" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/arrow-right.svg"
            ))),
            "icons/audio-lines.svg" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/audio-lines.svg"
            ))),
            "icons/audio-waveform.svg" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/audio-waveform.svg"
            ))),
            "icons/book-open-text.svg" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/book-open-text.svg"
            ))),
            "icons/cable.svg" => Some(Cow::Borrowed(include_bytes!("../assets/icons/cable.svg"))),
            "icons/check.svg" => Some(Cow::Borrowed(include_bytes!("../assets/icons/check.svg"))),
            "icons/chevron-down.svg" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/chevron-down.svg"
            ))),
            "icons/chevron-right.svg" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/chevron-right.svg"
            ))),
            "icons/circle-check.svg" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/circle-check.svg"
            ))),
            "icons/circle-gauge.svg" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/circle-gauge.svg"
            ))),
            "icons/copy.svg" => Some(Cow::Borrowed(include_bytes!("../assets/icons/copy.svg"))),
            "icons/external-link.svg" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/external-link.svg"
            ))),
            "icons/file-text.svg" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/file-text.svg"
            ))),
            "icons/folder-cog.svg" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/folder-cog.svg"
            ))),
            "icons/gauge.svg" => Some(Cow::Borrowed(include_bytes!("../assets/icons/gauge.svg"))),
            "icons/git-merge.svg" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/git-merge.svg"
            ))),
            "icons/info.svg" => Some(Cow::Borrowed(include_bytes!("../assets/icons/info.svg"))),
            "icons/languages.svg" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/languages.svg"
            ))),
            "icons/layout-dashboard.svg" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/layout-dashboard.svg"
            ))),
            "icons/lock-keyhole.svg" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/lock-keyhole.svg"
            ))),
            "icons/network.svg" => {
                Some(Cow::Borrowed(include_bytes!("../assets/icons/network.svg")))
            }
            "icons/play.svg" => Some(Cow::Borrowed(include_bytes!("../assets/icons/play.svg"))),
            "icons/power.svg" => Some(Cow::Borrowed(include_bytes!("../assets/icons/power.svg"))),
            "icons/radio.svg" => Some(Cow::Borrowed(include_bytes!("../assets/icons/radio.svg"))),
            "icons/refresh-cw.svg" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/refresh-cw.svg"
            ))),
            "icons/rotate-ccw.svg" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/rotate-ccw.svg"
            ))),
            "icons/route.svg" => Some(Cow::Borrowed(include_bytes!("../assets/icons/route.svg"))),
            "icons/save.svg" => Some(Cow::Borrowed(include_bytes!("../assets/icons/save.svg"))),
            "icons/shield-alert.svg" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/shield-alert.svg"
            ))),
            "icons/shield-check.svg" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/shield-check.svg"
            ))),
            "icons/sliders-horizontal.svg" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/sliders-horizontal.svg"
            ))),
            "icons/speaker.svg" => {
                Some(Cow::Borrowed(include_bytes!("../assets/icons/speaker.svg")))
            }
            "icons/square.svg" => Some(Cow::Borrowed(include_bytes!("../assets/icons/square.svg"))),
            "icons/sun-moon.svg" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/sun-moon.svg"
            ))),
            "icons/x.svg" => Some(Cow::Borrowed(include_bytes!("../assets/icons/x.svg"))),
            "icons/triangle-alert.svg" => Some(Cow::Borrowed(include_bytes!(
                "../assets/icons/triangle-alert.svg"
            ))),
            "icons/trash-2.svg" => {
                Some(Cow::Borrowed(include_bytes!("../assets/icons/trash-2.svg")))
            }
            _ => None,
        })
    }
    fn list(&self, _: &str) -> anyhow::Result<Vec<SharedString>> {
        Ok(vec![])
    }
}
