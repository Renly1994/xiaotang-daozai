//! 总览和详情共用一套进程操作。首次点按只冻结选择，确认按钮与排行榜分处不同高度。
use super::*;
use crate::performance::process::{ExitError, Prompt};

impl App {
    /// 悬停时在数值右边留出操作区。整行可点，交互 ID 绑定进程组而非名次。
    pub(super) fn process_action(&mut self, c: &Card, row: [f32; 3], program: &Process, by: View) -> f32 {
        if !c.live || program.instances.is_empty() {
            return 0.;
        }
        let [left, base, right] = row;
        let id = ("process-row", self.performance_view().key(), by.key(), &program.name);
        let r = c.hit(left - 3., base - 13., right - left + 6., 17., id);
        let allowed = program.instances.iter().any(|p| p.path().is_some());
        let hovered = r.hovered() || r.is_pointer_button_down_on();
        if r.clicked() || r.secondary_clicked() {
            self.performance.process_prompt = Prompt::new(program, by);
            if !allowed {
                self.say(crate::tr!("此进程受保护或无法核验身份", "This process is protected or unavailable"));
            }
        }
        if !hovered {
            return 0.;
        }
        let (ink, text) = if allowed {
            r.on_hover_cursor(egui::CursorIcon::PointingHand);
            (HOT, crate::tr!("结束", "End"))
        } else {
            (MUTED, crate::tr!("只读", "View only"))
        };
        let w = c.text_w(text, 9., W::Semibold) + 10.;
        c.fill(right - w, base - 12., w, 15., 5., alpha(ink, 0.17));
        c.centered_text(right - w / 2., base - 4.5, text, 9., W::Semibold, ink, H::Center);
        w + 5.
    }

    pub(super) fn process_dialog(&mut self, c: &Card) {
        let Some(prompt) = self.performance.process_prompt.as_mut() else { return };
        let count = prompt.count();
        c.fill(LEFT - 3., TOP_Y - 3., RIGHT - LEFT + 6., BODY_BOTTOM - TOP_Y + 6., 13., alpha(Color32::BLACK, 0.72));
        let [x, y, w, h] = [60., 63., 298., 164.];
        c.fill(x, y, w, h, 13., SURFACE);
        c.stroke(x + 0.5, y + 0.5, w - 1., h - 1., 12.5, 1., alpha(INK, 0.15));
        let left = x + 15.;
        let right = x + w - 15.;
        c.text(left, y + 23., crate::tr!("结束进程？", "End process?"), 13., W::Bold, INK, H::Left);
        if count > 1 {
            let center = right - 47.;
            for direction in [-1., 1.] {
                let cx = center + direction * 37.;
                let r = c.hit(cx - 11., y + 7., 22., 22., ("process-switch", direction > 0.))
                    .on_hover_cursor(egui::CursorIcon::PointingHand);
                c.circle(cx, y + 18., 9., if r.hovered() { GRID } else { RAISED });
                c.path(&[(cx - direction, y + 15.), (cx + direction * 2., y + 18.), (cx - direction, y + 21.)], 1.2, INK);
                if r.clicked() {
                    prompt.cycle(direction > 0.);
                }
            }
            c.centered_text(center, y + 18., &format!("{} / {count}", prompt.position()), 9.5, W::Semibold, INK, H::Center);
        }
        let instance = prompt.selected();
        let pid = instance.pid;
        let name = instance.executable_name().unwrap_or(&prompt.name);
        let pid_label = format!("PID {pid}");
        let max = right - left - c.text_w(&pid_label, 10., W::Semibold) - 10.;
        c.text(left, y + 48., &c.fit(name, 12., W::Semibold, max), 12., W::Semibold, INK, H::Left);
        c.text(right, y + 48., &pid_label, 10., W::Semibold, MUTED, H::Right);
        let cpu = format!("CPU  {:.1}%", instance.cpu);
        c.text(left, y + 66., &cpu, 10., W::Semibold, CPU_COLOR, H::Left);
        c.text(left + 104., y + 66., &format!("{}  {}", View::Memory.label(), bytes(instance.memory)), 10., W::Semibold, RAM, H::Left);
        let path = instance.path();
        let note = if let Some(exe) = path {
            let path_label = c.fit(exe, 9.5, W::Regular, right - left);
            c.text(left, y + 83., &path_label, 9.5, W::Regular, MUTED, H::Left);
            if c.live {
                c.hit(left, y + 35., right - left, 51., "process-info").on_hover_text(format!("{name}\n{exe}"));
            }
            crate::tr!("未保存的内容可能丢失，请先保存。", "Unsaved changes may be lost. Save your work first.")
        } else {
            crate::tr!("此进程受保护或无法核验身份。", "This process is protected or unavailable.")
        };
        c.seg((left, y + 94.), (right, y + 94.), 1., GRID);
        c.text(left, y + 112., note, 10., W::Regular, MUTED, H::Left);
        let outside = c.live && c.ui.ctx().input(|i| i.pointer.any_pressed() &&
            i.pointer.interact_pos().is_some_and(|p| !c.rect(x, y, w, h).contains(p)));
        let cancel = dialog_button(c, left, y + 124., crate::tr!("取消", "Cancel"), None, true);
        let confirm = dialog_button(c, right - 129., y + 124., crate::tr!("结束进程", "End process"), Some(pid), path.is_some());
        if outside || cancel {
            self.performance.process_prompt = None;
        } else if confirm {
            let Some(prompt) = self.performance.process_prompt.take() else { return };
            let message = match prompt.confirm() {
                Ok(()) => crate::tr!("已请求进程退出 · PID {pid}", "Quit requested · PID {pid}";),
                Err(ExitError::Changed) => crate::tr!("进程已退出或已变化，请重新选择", "Process changed or exited. Select it again.").into(),
                Err(ExitError::Protected) => crate::tr!("此进程受保护，无法结束", "This process is protected").into(),
                Err(ExitError::Denied) => crate::tr!("进程未接受退出请求，请检查权限", "Quit request failed. Check permissions.").into(),
            };
            self.say(message);
        }
    }
}

fn dialog_button(c: &Card, x: f32, y: f32, label: &str, target: Option<i32>, enabled: bool) -> bool {
    let button = c.hit(x, y, 129., 26., ("process-dialog-button", target));
    let hover = enabled && button.hovered();
    let (ink, bg) = if target.is_some() && enabled {
        (Color32::from_rgb(53, 17, 12), mix(HOT, Color32::WHITE, if hover { 0.18 } else { 0. }))
    } else {
        (if enabled { INK } else { FAINT }, if hover { GRID } else { RAISED })
    };
    c.fill(x, y, 129., 26., 7., bg);
    c.centered_text(x + 64.5, y + 13., label, 11., W::Semibold, ink, H::Center);
    c.live && enabled && button.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
}
