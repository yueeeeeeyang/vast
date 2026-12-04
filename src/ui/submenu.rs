use eframe::egui::{
    self, Event, Id, Ui,
    containers::menu::{MenuState, SubMenu},
};

/// 同层菜单共用一份按钮列表。先决定本帧显示哪一支，再绘制按钮，避免绘制顺序决定点击归属。
pub(super) fn menu_level(ui: &mut Ui, items: impl FnOnce(&mut Ui)) {
    let key = buttons_id(ui);
    let buttons = ui.data_mut(|data| data.remove_temp::<Vec<Id>>(key));
    if let Some(buttons) = buttons
        && let Some(open) = MenuState::from_ui(ui, |state, _| state.open_item)
    {
        switch_sibling(ui, open, &buttons);
    }
    items(ui);
}

fn buttons_id(ui: &Ui) -> Id {
    ui.layer_id().id.with("同级子菜单按钮")
}

/// 复用原生菜单的外观、边缘翻转和关闭行为；命中检测使用 egui 上一遍实际布局的按钮。
pub(super) fn button(ui: &mut Ui, label: &str, items: impl FnOnce(&mut Ui)) {
    let button = ui.menu_button(label, |ui| menu_level(ui, items)).response;
    ui.data_mut(|data| {
        data.get_temp_mut_or_default::<Vec<Id>>(buttons_id(ui))
            .push(button.id)
    });
}

fn switch_sibling(ui: &Ui, open: Id, buttons: &[Id]) {
    let ctx = ui.ctx();
    let layer = ui.layer_id();
    let Some(parent) = ctx.read_response(layer.id) else {
        return;
    };
    let bounds =
        (parent.rect - egui::Frame::menu(ui.style()).total_margin()).intersect(ui.clip_rect());
    // 一帧可能同时收到经过父行、进入弹层和按下鼠标。按下前最后经过的父行决定目标。
    let moves = ui.input(|input| {
        input
            .events
            .iter()
            .take_while(|event| !matches!(event, Event::PointerButton { pressed: true, .. }))
            .filter_map(|event| match event {
                Event::PointerMoved(pos) if bounds.contains(*pos) => Some(*pos),
                _ => None,
            })
            .collect::<Vec<_>>()
    });
    let Some(pos) = moves
        .into_iter()
        .rev()
        .find(|pos| ctx.layer_id_at(*pos) == Some(layer))
    else {
        return;
    };
    let Some(button) = buttons
        .iter()
        .filter_map(|id| ctx.read_response(*id))
        .find(|row| row.enabled() && row.layer_id == layer && row.interact_rect.contains(pos))
    else {
        return;
    };
    let target = SubMenu::id_from_widget_id(button.id);
    if target != open {
        // 原生菜单会清理上一遍未显示的分支，先标记即将绘制的目标，再切换父级唯一的打开项。
        MenuState::mark_shown(ctx, target);
        MenuState::from_ui(ui, |state, _| state.open_item = Some(target));
        ctx.request_discard("切换子菜单后在下一次按下前完成弹层测量");
    }
}
