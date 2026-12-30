use crate::{
    App,
    audio::{self, MIC_NAME, Mode, SYSTEM_NAME},
};
use eframe::egui::{self, Color32 as C, RichText, Ui, vec2};
use std::collections::{BTreeMap, BTreeSet};
impl App {
    pub fn live_audio(&self) -> audio::Snapshot {
        self.engine
            .as_ref()
            .map(|e| e.snapshot())
            .unwrap_or_default()
    }
    pub fn mixer(&mut self, ui: &mut Ui) {
        let length = self.len();
        let old = self.cfg.sound.clone();
        let sound = &mut self.cfg.sound;
        let (active, levels, errors) = if let Some(engine) = &self.engine {
            let s = engine.state.lock().unwrap();
            (s.active.clone(), s.levels.clone(), s.errors.clone())
        } else {
            (BTreeSet::new(), BTreeMap::new(), BTreeMap::new())
        };
        ui.horizontal(|ui| {
            ui.label(RichText::new("Микшер").size(18.).strong());
            ui.add_space(12.);
            for (mode, label) in [
                (Mode::Auto, "Авто"),
                (Mode::Selected, "Выборочно"),
                (Mode::Simple, "Система"),
            ] {
                ui.selectable_value(&mut sound.mode, mode, label);
            }
        });
        ui.weak(match sound.mode{
 Mode::Simple=>"Весь звук основного устройства одной дорожкой. Исключения приложений здесь не действуют.",
 Mode::Auto=>"Все обнаруженные приложения. Отключи «Запись», чтобы запомнить исключение.",
 Mode::Selected=>"Только отмеченные приложения. Для выбора запусти воспроизведение в нужном приложении."
 });
        let mut names = active.clone();
        names.extend(self.pinned.keys().cloned());
        names.insert(MIC_NAME.to_string());
        match sound.mode {
            Mode::Simple => {
                names.insert(SYSTEM_NAME.to_string());
            }
            Mode::Auto => names.extend(sound.excluded.iter().cloned()),
            Mode::Selected => names.extend(sound.allowed.iter().cloned()),
        }
        let mut names = names.into_iter().collect::<Vec<_>>();
        names.sort_by_key(|s| s != MIC_NAME);
        let mut count = 0;
        ui.horizontal(|ui| {
            ui.add_sized([224., 18.], egui::Label::new("Источник"));
            ui.add_sized([140., 18.], egui::Label::new("Сейчас"));
            ui.add_sized([128., 18.], egui::Label::new("Запись"));
            ui.add_sized([128., 18.], egui::Label::new("В этот клип"));
        });
        let bounds = self
            .frozen
            .iter()
            .enumerate()
            .filter(|(i, _)| self.chosen >= 2 || *i == self.chosen)
            .filter_map(|(_, c)| {
                let base = c.0.len().checked_sub(length)?;
                let start = c.0.get(base + self.start / 10)?.end
                    - std::time::Duration::from_millis(1000 - 100 * (self.start % 10) as u64);
                Some((
                    start,
                    start + std::time::Duration::from_millis((self.end - self.start) as u64 * 100),
                ))
            })
            .collect::<Vec<_>>();
        egui::ScrollArea::vertical()
            .id_salt("mixer")
            .max_height(190.)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for name in names {
                    let has = self.pinned.get(&name).is_some_and(|packets| {
                        packets.iter().any(|p| {
                            bounds.iter().any(|(a, b)| {
                                p.at < *b
                                    && p.at
                                        + std::time::Duration::from_secs_f64(
                                            p.samples.len() as f64 / 96000.,
                                        )
                                        > *a
                            })
                        })
                    });
                    let enabled =
                        name == MIC_NAME || ((name == SYSTEM_NAME) == (sound.mode == Mode::Simple));
                    if !enabled && !has {
                        continue;
                    }
                    ui.horizontal(|ui| {
                        ui.add_sized(
                            [224., 28.],
                            egui::Label::new(
                                RichText::new(name.trim_end_matches(".exe")).color(C::WHITE),
                            )
                            .truncate(),
                        )
                        .on_hover_text(&name);
                        let on = sound.records(&name);
                        let level = levels
                            .get(&name)
                            .filter(|(at, _)| at.elapsed().as_millis() < 350 && on)
                            .map(|(_, n)| (*n as f32 / 32768.).sqrt())
                            .unwrap_or_default();
                        ui.allocate_ui(vec2(140., 24.), |ui| {
                            if let Some(msg) = errors.get(&name) {
                                ui.colored_label(C::LIGHT_RED, "Ошибка").on_hover_text(msg);
                            } else if self.cfg.paused || !active.contains(&name) || !on {
                                ui.weak("—");
                            } else {
                                ui.add(
                                    egui::ProgressBar::new(level)
                                        .desired_width(128.)
                                        .desired_height(7.)
                                        .fill(C::from_gray(215)),
                                );
                            }
                        });
                        let mut record = on;
                        ui.allocate_ui(vec2(128., 24.), |ui| {
                            if ui
                                .add_enabled(
                                    enabled && name != SYSTEM_NAME,
                                    egui::Checkbox::new(
                                        &mut record,
                                        if on { "Вкл" } else { "Выкл" },
                                    ),
                                )
                                .changed()
                            {
                                sound.set(&name, record)
                            }
                        });
                        let mut include = has && !self.omit.contains(&name);
                        let label = if has {
                            "Добавить"
                        } else {
                            "Нет звука"
                        };
                        if ui
                            .add_enabled(has, egui::Checkbox::new(&mut include, label))
                            .changed()
                        {
                            self.follow = false;
                            if include {
                                self.omit.remove(&name);
                            } else {
                                self.omit.insert(name.clone());
                            }
                        }
                        if include {
                            count += 1;
                        }
                    });
                }
            });
        ui.separator();
        ui.horizontal(|ui| {
            ui.checkbox(&mut sound.mix, "Общий микс");
            ui.checkbox(&mut sound.stems, "Отдельные дорожки");
            if !sound.mix && !sound.stems || count == 0 {
                ui.weak("Клип без звука");
            } else {
                ui.weak(format!(
                    "Дорожек в MP4  {}",
                    usize::from(sound.mix) + usize::from(sound.stems) * count
                ));
            }
        });
        if let Some(e) = errors.get("WASAPI") {
            ui.colored_label(C::LIGHT_RED, e);
        } else {
            ui.weak("«Запись» действует на будущее. «В этот клип» меняет только текущий экспорт.");
        }
        if *sound != old {
            self.draft.sound = sound.clone();
            if let Some(e) = &self.engine {
                e.update(sound.clone())
            }
            if self.smoke.is_none()
                && let Err(e) = self.cfg.save()
            {
                self.status = e.to_string()
            }
        }
    }
}
