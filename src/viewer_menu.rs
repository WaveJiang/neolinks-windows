//! Native commands shared by the canvas context menu and the narrow toolbar.
use crate::{
    strings,
    view::Action::{self, *},
    App, Model,
};
use std::cell::RefCell;
use windows::{
    core::{HSTRING, PCWSTR},
    Win32::{
        Foundation::{HWND, POINT},
        UI::WindowsAndMessaging::{
            AppendMenuW, CreatePopupMenu, DestroyMenu, TrackPopupMenu, MF_CHECKED, MF_SEPARATOR,
            MF_STRING, MF_UNCHECKED, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_NONOTIFY, TPM_RETURNCMD,
            TPM_RIGHTALIGN, TPM_RIGHTBUTTON, TPM_TOPALIGN,
        },
    },
};

#[derive(Default)]
struct Menu {
    groups: Vec<Vec<Action>>,
    checked: Vec<Action>,
    lang: usize,
    full: bool,
    dark: bool,
    gif_ended: bool,
    generation: u64,
}

impl Menu {
    fn for_model(m: &Model) -> Self {
        let mut menu = Self {
            lang: m.lang,
            full: m.saved.is_some(),
            dark: m.theme.dark(),
            gif_ended: m.gif.ended,
            generation: m.generation,
            ..Default::default()
        };
        if m.image_ready() {
            menu.groups
                .push(vec![CopyImage, CopyName, CopyPath, RevealFile]);
            menu.groups.push(vec![Rename, Delete]);
            let mut view = vec![Actual, Fit, In, Out, Rotate];
            if m.live.clip.is_some() {
                view.extend([Live, Mute]);
            }
            if m.gif.animated {
                view.push(Gif);
            }
            menu.groups.push(view);
        }
        let mut commands = vec![Open, OpenFolder];
        if !m.history_back.is_empty() {
            commands.push(Back);
        }
        if !m.history_forward.is_empty() {
            commands.push(Forward);
        }
        if m.files.len() > 1 {
            commands.push(Film);
            commands.push(Sort);
        }
        if m.files.len() > 1 || m.slideshow {
            commands.push(Slideshow);
        }
        if !m.error && !m.files.is_empty() {
            commands.push(Info);
        }
        commands.push(Theme);
        if m.image_ready() || menu.full {
            commands.push(Full);
        }
        menu.groups.push(commands);
        if m.info.is_open() {
            menu.checked.push(Info);
        }
        if m.film.is_open() {
            menu.checked.push(Film);
        }
        if m.live.active() {
            menu.checked.push(Live);
        }
        if m.live.muted {
            menu.checked.push(Mute);
        }
        if m.gif.animated && !m.gif.paused && !m.gif.ended {
            menu.checked.push(Gif);
        }
        if m.slideshow {
            menu.checked.push(Slideshow);
        }
        menu
    }

    unsafe fn show(&self, hwnd: HWND, point: POINT, above: bool) -> Option<Action> {
        let handle = CreatePopupMenu().ok()?;
        let mut actions = Vec::new();
        let result = (|| {
            for group in &self.groups {
                if !actions.is_empty() {
                    AppendMenuW(handle, MF_SEPARATOR, 0, PCWSTR::null()).ok()?;
                }
                for &action in group {
                    let (mut title, key) = action.caption(self.lang, self.full, self.dark);
                    let active = self.checked.contains(&action);
                    if action == Live && active {
                        title = strings::LIVE_STOP[self.lang];
                    } else if action == Gif && active {
                        title = strings::GIF_PAUSE[self.lang];
                    } else if action == Gif && self.gif_ended {
                        title = strings::GIF_REPLAY[self.lang];
                    } else if action == Slideshow && active {
                        title = strings::SLIDESHOW_STOP[self.lang];
                    }
                    let title = if key.is_empty() {
                        title.to_owned()
                    } else {
                        format!("{title}\t{key}")
                    };
                    actions.push(action);
                    let flags = if active { MF_CHECKED } else { MF_UNCHECKED };
                    AppendMenuW(
                        handle,
                        MF_STRING | flags,
                        actions.len(),
                        &HSTRING::from(title),
                    )
                    .ok()?;
                }
            }
            let align = if above {
                TPM_BOTTOMALIGN | TPM_RIGHTALIGN
            } else {
                TPM_TOPALIGN | TPM_LEFTALIGN
            };
            let id = TrackPopupMenu(
                handle,
                align | TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
                point.x,
                point.y,
                None,
                hwnd,
                None,
            )
            .0 as usize;
            actions.get(id.checked_sub(1)?).copied()
        })();
        let _ = DestroyMenu(handle);
        result
    }
}

pub unsafe fn popup(hwnd: HWND, cell: &RefCell<App>, point: POINT, above: bool) {
    // TrackPopupMenu pumps messages, including decode replies and Live frames.
    let menu = Menu::for_model(&cell.borrow().m);
    if let Some(action) = menu.show(hwnd, point, above) {
        let mut app = cell.borrow_mut();
        if app.m.generation == menu.generation {
            app.act(action);
        }
    }
}

pub unsafe fn sort_popup(hwnd: HWND, cell: &RefCell<App>) {
    use crate::{collection::Field, strings::*};
    use windows::Win32::{Graphics::Gdi::ClientToScreen, UI::WindowsAndMessaging::GetCursorPos};
    let (lang, selected, generation, anchor) = {
        let app = cell.borrow();
        let m = &app.m;
        if m.files.len() < 2 {
            return;
        }
        let anchor = m.film_layout(true).map(|strip| {
            let b = strip.sort_button();
            POINT {
                x: ((b.x + 16.) * m.dpi) as i32,
                y: ((strip.strip.top - 6.) * m.dpi) as i32,
            }
        });
        (m.lang, m.requested_order.or(m.order), m.generation, anchor)
    };
    let mut pt = anchor.unwrap_or_default();
    let align = if anchor.is_some() {
        let _ = ClientToScreen(hwnd, &mut pt);
        TPM_BOTTOMALIGN | TPM_RIGHTALIGN
    } else {
        let _ = GetCursorPos(&mut pt);
        TPM_TOPALIGN | TPM_LEFTALIGN
    };
    let Ok(handle) = CreatePopupMenu() else {
        return;
    };
    let fields = [Field::Name, Field::Taken, Field::Modified, Field::Size];
    let labels = [
        SORT_NAME,
        SORT_TAKEN,
        SORT_MODIFIED,
        SORT_SIZE,
        SORT_ASCENDING,
        SORT_DESCENDING,
    ];
    let mut order = selected.unwrap_or_default();
    for (i, label) in labels.into_iter().enumerate() {
        if i == 4 {
            let _ = AppendMenuW(handle, MF_SEPARATOR, 0, PCWSTR::null());
        }
        let checked = selected.is_some()
            && match fields.get(i) {
                Some(field) => *field == order.field,
                None => (i == 5) == order.descending,
            };
        let flags = if checked { MF_CHECKED } else { MF_UNCHECKED };
        let _ = AppendMenuW(
            handle,
            MF_STRING | flags,
            i + 1,
            &HSTRING::from(label[lang]),
        );
    }
    let id = TrackPopupMenu(
        handle,
        align | TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
        pt.x,
        pt.y,
        None,
        hwnd,
        None,
    )
    .0 as usize;
    let _ = DestroyMenu(handle);
    match id {
        1..=4 => order.field = fields[id - 1],
        5 | 6 => order.descending = id == 6,
        _ => return,
    }
    let mut app = cell.borrow_mut();
    if app.m.generation == generation {
        app.sort_files(order);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_does_not_target_stale_pixels_while_paging() {
        let mut m = Model::default();
        m.files.push("a.jpg".into());
        m.files.push("b.jpg".into());
        m.pixels = Some(std::sync::Arc::new(crate::photos::Pixels {
            w: 1,
            h: 1,
            data: vec![0; 4],
        }));
        m.shown = Some(0);
        let actions = |m: &Model| {
            Menu::for_model(m)
                .groups
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
        };
        let ready = actions(&m);
        assert!(!ready.contains(&Gif) && !ready.contains(&Mute));
        m.gif.animated = true;
        assert!(actions(&m).contains(&Gif));
        assert!(Menu::for_model(&m).checked.contains(&Gif));
        m.gif.paused = true;
        assert!(!Menu::for_model(&m).checked.contains(&Gif));
        for action in [
            CopyImage, CopyName, CopyPath, RevealFile, Open, Film, Info, Theme, Full, Rotate, In,
            Out,
        ] {
            assert!(ready.contains(&action));
        }
        m.generation += 1;
        assert!(!actions(&m).contains(&Gif));
        assert!(!actions(&m).contains(&CopyImage));
        assert!(!actions(&m).contains(&RevealFile));
        m.error = true;
        assert!(!actions(&m).contains(&Info));
        assert!(actions(&m).contains(&Open));
    }
}
