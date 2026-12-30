//! Downloads → Automatically delete history.
use crate::dialogs::{Outcome, window};
use crate::winui::{self, ButtonKind, LIGHT_BG, LIGHT_TEXT, r, text};
use chrono::NaiveDate;
use egui::vec2;

pub enum Choice {
    Days(u32),
    Before(NaiveDate),
}
pub struct Dialog {
    mode: usize,
    days: String,
    date: String,
}
impl Dialog {
    pub fn new(days: u32) -> Self {
        Self {
            mode: usize::from(days != 0),
            days: if days == 0 { 30 } else { days }.to_string(),
            date: crate::clock::now().date_naive().to_string(),
        }
    }
    fn choice(&self) -> Option<Choice> {
        match self.mode {
            0 => Some(Choice::Days(0)),
            1 => self
                .days
                .trim()
                .parse::<u32>()
                .ok()
                .filter(|d| *d > 0)
                .map(Choice::Days),
            _ => NaiveDate::parse_from_str(self.date.trim(), "%Y-%m-%d")
                .ok()
                .filter(|d| *d <= crate::clock::now().date_naive())
                .map(Choice::Before),
        }
    }
    pub fn show(&mut self, ctx: &egui::Context) -> Outcome<Choice> {
        window(
            ctx,
            "history-cleanup",
            "Automatically delete history",
            [420.0, 212.0],
            false,
            LIGHT_BG(),
            |ui, o| {
                let p = ui.painter().clone();
                text(
                    &p,
                    o.x + 14.0,
                    o.y + 20.0,
                    crate::i18n::t("Only completed entries are removed. Files stay on disk."),
                    LIGHT_TEXT(),
                );
                let radios = [
                    winui::radio_light(
                        ui,
                        o + vec2(16., 36.),
                        self.mode == 0,
                        "Disable automatic cleanup",
                        true,
                    ),
                    winui::radio_light(
                        ui,
                        o + vec2(16., 66.),
                        self.mode == 1,
                        "Automatically remove after",
                        true,
                    ),
                    winui::radio_light(
                        ui,
                        o + vec2(16., 96.),
                        self.mode == 2,
                        "Remove once before",
                        true,
                    ),
                ];
                if let Some(n) = radios
                    .iter()
                    .position(|r| r.clicked())
                    .or_else(|| winui::radio_keys(ui, &radios))
                {
                    self.mode = n;
                }
                winui::edit_light(
                    ui,
                    r(o, 216., 61., 80., 23.),
                    &mut self.days,
                    self.mode == 1,
                    false,
                );
                text(
                    &p,
                    o.x + 304.,
                    o.y + 76.,
                    crate::i18n::t("days"),
                    LIGHT_TEXT(),
                );
                winui::edit_light(
                    ui,
                    r(o, 216., 91., 112., 23.),
                    &mut self.date,
                    self.mode == 2,
                    false,
                );
                let choice = self.choice();
                let hint = match (self.mode, choice.is_some()) {
                    (2, false) => {
                        crate::i18n::t("Enter today or an earlier date in YYYY-MM-DD format.")
                    }
                    (2, true) => {
                        crate::i18n::t("YYYY-MM-DD. This leaves your automatic schedule unchanged.")
                    }
                    (1, false) => crate::i18n::t("Enter a whole number of days greater than zero."),
                    (1, true) => crate::i18n::t(
                        "Runs when saved, at startup and hourly while Orbit is open.",
                    ),
                    _ => crate::i18n::t("Completed downloads will remain in history."),
                };
                text(&p, o.x + 14., o.y + 141., hint, LIGHT_TEXT());
                winui::etched_h(&p, o.x + 12., o.y + 159., 396.);
                let ok = winui::button_light(
                    ui,
                    r(o, 216., 174., 100., 24.),
                    if self.mode == 2 {
                        crate::i18n::mark("Remove now")
                    } else {
                        crate::i18n::mark("Save")
                    },
                    if choice.is_some() {
                        ButtonKind::Default
                    } else {
                        ButtonKind::Disabled
                    },
                    false,
                );
                if winui::button_light(
                    ui,
                    r(o, 326., 174., 80., 24.),
                    "Cancel",
                    ButtonKind::Normal,
                    false,
                )
                .clicked()
                    || winui::escape_pressed(ui)
                {
                    return Outcome::Closed;
                }
                if (ok.clicked() || winui::enter_pressed(ui))
                    && let Some(c) = choice
                {
                    return Outcome::Done(c);
                }
                Outcome::Open
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cleanup_requires_a_valid_age_or_cutoff() {
        let mut d = Dialog::new(0);
        assert!(matches!(d.choice(), Some(Choice::Days(0))));
        d.mode = 1;
        for value in ["0", "-1", "1.5", ""] {
            d.days = value.into();
            assert!(d.choice().is_none());
        }
        d.mode = 2;
        d.date = "2025-02-29".into();
        assert!(d.choice().is_none());
        d.date = "2024-02-29".into();
        assert!(matches!(d.choice(), Some(Choice::Before(_))));
    }
}
