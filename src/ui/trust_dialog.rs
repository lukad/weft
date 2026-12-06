//! Restricted mode. Views and project files can name programs for Weft to
//! run, as value filters and decoders. Weft runs them only for folders the
//! user trusts, and asks about a folder the first time its files name one,
//! as Zed asks about a project. A program the user adds is no exception.

use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::kbd::Kbd;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::*;
use weft_core::filter::shown;
use weft_core::view_file::command_line_in;

use crate::document::Untrusted;
use crate::settings::real_folder;

/// Changes each time the trusted folders do, so every window runs or stops
/// the programs that trust lets run.
#[derive(Default)]
pub struct TrustChanged(pub u64);

impl Global for TrustChanged {}

/// Tells every window that the trusted folders changed.
pub fn trust_changed(cx: &mut App) {
    let next = cx.try_global::<TrustChanged>().map_or(0, |t| t.0) + 1;
    cx.set_global(TrustChanged(next));
}

/// What the dialog is about.
pub enum Ask {
    /// The folders in `roots` are not trusted, and `programs` from them
    /// did not run, maybe none.
    Restricted {
        roots: Vec<PathBuf>,
        programs: Vec<Untrusted>,
    },
    /// `root` is trusted, as the trusted folder `by` holds it.
    Trusted { root: PathBuf, by: PathBuf },
}

/// What the user chose.
pub enum Answer {
    /// Trust these folders, the asked ones or a parent of them.
    Trust(Vec<PathBuf>),
    /// Stop trusting this folder.
    StopTrusting(PathBuf),
}

/// Shows `ask`. `answered` gets the user's choice, `closed` runs however
/// the dialog goes away.
pub fn open(
    ask: Ask,
    answered: impl Fn(Answer, &mut Window, &mut App) + 'static,
    closed: impl Fn(&mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let answered = Rc::new(answered);
    let closed = Rc::new(closed);
    match ask {
        Ask::Restricted { roots, programs } => restricted(roots, programs, answered, closed, window, cx),
        Ask::Trusted { root, by } => trusted(root, by, answered, closed, window, cx),
    }
}

type Answered = Rc<dyn Fn(Answer, &mut Window, &mut App)>;
type Closed = Rc<dyn Fn(&mut Window, &mut App)>;

/// The form of the restricted dialog: the parent folder to trust instead,
/// and what is wrong with it.
struct Form {
    roots: Vec<PathBuf>,
    programs: Vec<(Untrusted, String)>,
    parent: Option<Entity<InputState>>,
    whole_parent: bool,
    error: Option<SharedString>,
}

impl Form {
    /// The folders to trust, or what is wrong with the parent typed.
    fn chosen(&self, cx: &App) -> Result<Vec<PathBuf>, SharedString> {
        let Some(parent) = self.parent.as_ref().filter(|_| self.whole_parent) else {
            return Ok(self.roots.clone());
        };
        let typed = parent.read(cx).value().trim().to_string();
        let folder = from_home(&typed);
        if typed.is_empty() || !folder.is_dir() {
            return Err(format!("{} is no folder.", if typed.is_empty() { "That" } else { &typed }).into());
        }
        if too_wide(&folder) {
            return Err(format!(
                "Trusting {typed} would let every file below it run programs. Pick a folder that holds only \
                 your projects."
            )
            .into());
        }
        let real = real_folder(&folder);
        match self.roots.iter().find(|r| !real_folder(r).starts_with(&real)) {
            Some(root) => Err(format!("{} does not hold {}.", typed, home_relative(root)).into()),
            None => Ok(vec![folder]),
        }
    }
}

impl Render for Form {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let mono = theme.mono_font_family.clone();
        let muted = theme.muted_foreground;
        let folders = v_flex().gap_0p5().children(self.roots.iter().map(|r| {
            div()
                .font_family(mono.clone())
                .text_sm()
                .child(shown(&home_relative(r)).into_owned())
        }));
        let (folder, files) = match self.roots.len() {
            1 => ("this folder", "Its views and project file"),
            _ => ("these folders", "Their views and project files"),
        };
        let mut body = v_flex().gap_3().child(folders).child(div().text_sm().child(format!(
            "{files} can name programs for Weft to run, which can do anything you can. Weft runs them only \
                 once you trust {folder}. Until then the rows they fill stay empty."
        )));
        if !self.programs.is_empty() {
            let rows = self.programs.iter().map(|(p, command)| {
                v_flex()
                    .gap_0p5()
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(format!("{} {}", p.what, shown(&p.name))),
                    )
                    .child(div().font_family(mono.clone()).text_sm().child(command.clone()))
            });
            body = body.child(
                v_flex()
                    .gap_2()
                    .p_2()
                    .rounded(theme.radius)
                    .border_1()
                    .border_color(theme.border)
                    .child(div().text_xs().text_color(muted).child("Not run:"))
                    .children(rows),
            );
        }
        if let Some(parent) = &self.parent {
            let checked = self.whole_parent;
            body = body.child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        Checkbox::new("trust-parent")
                            .label("Trust all folders in")
                            .checked(checked)
                            .on_click(cx.listener(|form, checked: &bool, _, cx| {
                                form.whole_parent = *checked;
                                form.error = None;
                                cx.notify();
                            })),
                    )
                    .child(div().flex_1().child(Input::new(parent).small())),
            );
        }
        if let Some(error) = &self.error {
            body = body.child(div().text_xs().text_color(theme.danger).child(error.clone()));
        }
        body
    }
}

fn restricted(
    roots: Vec<PathBuf>,
    programs: Vec<Untrusted>,
    answered: Answered,
    closed: Closed,
    window: &mut Window,
    cx: &mut App,
) {
    // Commands show as the files write them, not as the absolute paths
    // Weft runs.
    let programs: Vec<(Untrusted, String)> = programs
        .into_iter()
        .map(|p| {
            let command = command_line_in(&p.program, &p.folder);
            (p, command)
        })
        .collect();
    let parent = match roots.as_slice() {
        // Never one so wide that a click would trust most of the disk.
        [root] => root.parent().filter(|p| !too_wide(p)).map(Path::to_path_buf),
        _ => None,
    };
    let form = cx.new(|cx| Form {
        parent: parent.map(|p| cx.new(|cx| InputState::new(window, cx).default_value(home_relative(&p)))),
        roots,
        programs,
        whole_parent: false,
        error: None,
    });
    let trust = {
        let (form, answered, closed) = (form.clone(), answered.clone(), closed.clone());
        Rc::new(
            move |window: &mut Window, cx: &mut App| match form.read(cx).chosen(cx) {
                Ok(folders) => {
                    // Closing it from here skips its on_close.
                    window.close_dialog(cx);
                    answered(Answer::Trust(folders), window, cx);
                    closed(window, cx);
                }
                Err(e) => form.update(cx, |f, cx| {
                    f.error = Some(e);
                    cx.notify();
                }),
            },
        )
    };
    window.open_dialog(cx, move |dialog, _, cx| {
        let on_press = trust.clone();
        let label = if form.read(cx).programs.is_empty() {
            "Trust Folder"
        } else {
            "Trust and Run"
        };
        let (stay_closed, enter_closed) = (closed.clone(), closed.clone());
        let on_close = closed.clone();
        dialog
            .title(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(Icon::new(Lucide::ShieldAlert).text_color(cx.theme().warning))
                    .child("Restricted Mode"),
            )
            .width(px(560.))
            .child(form.clone())
            .footer(
                DialogFooter::new()
                    .child(
                        Button::new("trust-stay")
                            .primary()
                            .label("Stay Restricted")
                            .child(kbd("enter"))
                            .on_click(move |_, window, cx| {
                                window.close_dialog(cx);
                                stay_closed(window, cx);
                            }),
                    )
                    .child(
                        Button::new("trust-ok")
                            .label(label)
                            .on_click(move |_, window, cx| on_press(window, cx)),
                    ),
            )
            // Enter keeps the programs from running. The dialog comes up on
            // its own when a file loads, and a key pressed for something
            // else must not trust a folder.
            .on_ok(move |_, window, cx| {
                window.close_dialog(cx);
                enter_closed(window, cx);
                false
            })
            .on_close(move |_, window, cx| on_close(window, cx))
    });
}

fn trusted(root: PathBuf, by: PathBuf, answered: Answered, closed: Closed, window: &mut Window, cx: &mut App) {
    let same = real_folder(&root) == by;
    window.open_dialog(cx, move |dialog, _, cx| {
        let theme = cx.theme();
        let mut body = v_flex().gap_3().child(
            div()
                .font_family(theme.mono_font_family.clone())
                .text_sm()
                .child(shown(&home_relative(&root)).into_owned()),
        );
        body = body.child(div().text_sm().child(if same {
            "You trust this folder. Its views and project file run the programs they name.".to_string()
        } else {
            format!(
                "You trust all folders in {}, this one too. Its views and project file run the programs they name.",
                shown(&home_relative(&by))
            )
        }));
        let (stop_by, stop_closed, done_closed, on_close) =
            (by.clone(), closed.clone(), closed.clone(), closed.clone());
        let answered = answered.clone();
        let stop_label = if same {
            "Stop Trusting".to_string()
        } else {
            format!("Stop Trusting {}", shown(&home_relative(&by)))
        };
        dialog
            .title(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(Icon::new(Lucide::ShieldCheck).text_color(theme.success))
                    .child("Trusted Folder"),
            )
            .width(px(520.))
            .child(body)
            .footer(
                DialogFooter::new()
                    .child(
                        Button::new("trust-stop")
                            .label(stop_label)
                            .on_click(move |_, window, cx| {
                                window.close_dialog(cx);
                                answered(Answer::StopTrusting(stop_by.clone()), window, cx);
                                stop_closed(window, cx);
                            }),
                    )
                    .child(
                        Button::new("trust-done")
                            .primary()
                            .label("Done")
                            .on_click(move |_, window, cx| {
                                window.close_dialog(cx);
                                done_closed(window, cx);
                            }),
                    ),
            )
            .on_close(move |_, window, cx| on_close(window, cx))
    });
}

fn kbd(key: &'static str) -> Kbd {
    Kbd::new(Keystroke::parse(key).expect("a key Weft names")).appearance(false)
}

/// `path` with the home folder written `~`, as people read it.
pub fn home_relative(path: &Path) -> String {
    if let Some(home) = dirs::home_dir()
        && let Ok(rest) = path.strip_prefix(&home)
    {
        if rest.as_os_str().is_empty() {
            return "~".into();
        }
        return format!("~{}{}", std::path::MAIN_SEPARATOR, rest.display());
    }
    path.display().to_string()
}

/// Whether trusting `folder` would trust far more than projects: the home
/// folder or one that holds it, a drive or the root, or a folder right in
/// it like `/tmp` or `C:\Users`.
fn too_wide(folder: &Path) -> bool {
    let real = real_folder(folder);
    let home = dirs::home_dir().map(|h| real_folder(&h));
    if home.is_some_and(|h| h.starts_with(&real)) {
        return true;
    }
    real.parent().and_then(Path::parent).is_none()
}

/// Undoes `home_relative` for a path the user typed.
fn from_home(typed: &str) -> PathBuf {
    let rest = typed.strip_prefix("~/").or_else(|| typed.strip_prefix("~\\"));
    match (rest, dirs::home_dir()) {
        (Some(rest), Some(home)) => home.join(rest),
        _ if typed == "~" => dirs::home_dir().unwrap_or_default(),
        _ => PathBuf::from(typed),
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::{from_home, home_relative, too_wide};

    #[test]
    fn home_paths_go_both_ways() {
        let Some(home) = dirs::home_dir() else {
            return;
        };
        let code = home.join("code");
        assert_eq!(home_relative(&code), format!("~{}code", std::path::MAIN_SEPARATOR));
        assert_eq!(from_home(&home_relative(&code)), code);
        assert_eq!(from_home("~"), home);
        assert_eq!(from_home("/opt/x"), PathBuf::from("/opt/x"));
    }

    #[test]
    fn the_home_folder_and_the_disk_are_too_wide_to_trust() {
        let Some(home) = dirs::home_dir() else {
            return;
        };
        assert!(too_wide(&home));
        assert!(!too_wide(&home.join("code").join("proj")));
        let root = home.ancestors().last().unwrap();
        assert!(too_wide(root));
        // A folder right in the root, like /Users or /tmp.
        assert!(too_wide(home.ancestors().nth(home.ancestors().count() - 2).unwrap()));
    }
}
