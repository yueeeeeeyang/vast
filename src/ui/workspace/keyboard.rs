//! 窗格快捷键在正文接收事件前处理，避免把分屏键也发送给 Shell。
use eframe::egui::{Context, Event, Key, KeyboardShortcut, Modifiers};

use super::Direction;

pub(super) enum Action {
    Split(Direction),
    Focus(Direction),
}

/// 菜单提示与事件匹配共用键位；非 macOS 保留 Ctrl+D 作为 Shell 输入。
pub(super) fn split_keys(direction: Direction) -> Option<KeyboardShortcut> {
    let command = Modifiers::COMMAND;
    let shift = command | Modifiers::SHIFT;
    let (modifiers, key) = match direction {
        Direction::Right if cfg!(target_os = "macos") => (command, Key::D),
        Direction::Right => (shift, Key::D),
        Direction::Down if cfg!(target_os = "macos") => (shift, Key::D),
        Direction::Down => (shift, Key::E),
        _ => return None,
    };
    Some(KeyboardShortcut::new(modifiers, key))
}

fn action(key: Key, modifiers: Modifiers, is_split: bool) -> Option<Action> {
    if is_split && modifiers.matches_exact(Modifiers::COMMAND | Modifiers::ALT) {
        let direction = match key {
            Key::ArrowRight => Direction::Right,
            Key::ArrowLeft => Direction::Left,
            Key::ArrowDown => Direction::Down,
            Key::ArrowUp => Direction::Up,
            _ => return None,
        };
        return Some(Action::Focus(direction));
    }
    [Direction::Right, Direction::Down]
        .into_iter()
        .find_map(|direction| {
            let shortcut = split_keys(direction)?;
            (key == shortcut.logical_key && modifiers.matches_exact(shortcut.modifiers))
                .then_some(Action::Split(direction))
        })
}

/// 每次按下只执行一次布局操作，同时消费自动重复事件，避免长按创建许多 Shell。
pub(super) fn shortcut(ctx: &Context, is_split: bool) -> Option<Action> {
    ctx.input_mut(|input| {
        let mut selected = None;
        input.events.retain(|event| {
            if let Event::Key {
                key,
                modifiers,
                pressed,
                repeat,
                ..
            } = event
                && let Some(action) = action(*key, *modifiers, is_split)
            {
                if *pressed && !repeat && selected.is_none() {
                    selected = Some(action);
                }
                return false;
            }
            true
        });
        selected
    })
}
