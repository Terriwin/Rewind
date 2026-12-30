use super::*;
use egui::{Button, Color32 as C, RichText as Text, Slider, Ui, vec2};
fn clock(n: usize) -> String {
    format!("{:02}:{:02}", n / 60, n % 60)
}
fn action(ui: &mut Ui, label: &str) -> bool {
    ui.add_sized(
        [182., 36.],
        Button::new(Text::new(label).color(C::from_gray(22)).strong())
            .fill(C::from_gray(236))
            .corner_radius(8),
    )
    .clicked()
}
impl App {
    pub fn panel(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        let mut v = egui::Visuals::dark();
        v.selection.bg_fill = C::from_gray(75);
        v.selection.stroke.color = C::WHITE;
        v.hyperlink_color = C::WHITE;
        v.weak_text_color = Some(C::from_gray(165));
        ui.style_mut().visuals = v;
        ui.spacing_mut().item_spacing = vec2(10., 10.);
        ui.spacing_mut().button_padding = vec2(12., 7.);
        egui::Frame::new()
            .fill(C::from_gray(23))
            .inner_margin(22)
            .show(ui, |ui| {
                ui.set_min_size(vec2(692., 546.));
                let mut ram = self
                    .engine
                    .as_ref()
                    .map(|e| e.state.lock().unwrap().bytes)
                    .unwrap_or_default();
                let mut live = 0;
                let mut error = String::new();
                for r in self.rec.iter().flatten() {
                    let (s, b) = r.ring.lock().unwrap().stats();
                    ram += b;
                    live = live.max(s);
                    let msg = r.error.lock().unwrap();
                    if !msg.is_empty() {
                        error = msg.clone()
                    }
                }
                ui.horizontal(|ui| {
                    let (icon, _) = ui.allocate_exact_size(vec2(25., 22.), egui::Sense::hover());
                    for dx in [0., 12.] {
                        let a = icon.left_center() + vec2(dx, 0.);
                        ui.painter().add(egui::Shape::convex_polygon(
                            vec![a, a + vec2(12., -9.), a + vec2(12., 9.)],
                            C::WHITE,
                            egui::Stroke::NONE,
                        ));
                    }
                    let title = ui.add(
                        egui::Label::new(Text::new("Rewind").size(23.).strong().color(C::WHITE))
                            .sense(egui::Sense::drag()),
                    );
                    if title.drag_started() {
                        ctx.send_viewport_cmd(V::StartDrag)
                    }
                    ui.add_space(16.);
                    ui.weak(if self.cfg.paused {
                        "ПАУЗА".into()
                    } else if !error.is_empty() {
                        "СБОЙ ЗАХВАТА".into()
                    } else {
                        format!("REC   {}", clock(live))
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .button("×")
                            .on_hover_text("Скрыть в трей   Esc")
                            .clicked()
                        {
                            self.toggle(&ctx)
                        }
                        if ui
                            .button(if self.settings {
                                "Назад"
                            } else {
                                "Настройки"
                            })
                            .clicked()
                        {
                            self.show_resources = false;
                            self.editor.pause();
                            self.mixing = false;
                            self.settings = !self.settings;
                            if self.settings {
                                match startup::enabled() {
                                    Ok(on) => self.startup_enabled = on,
                                    Err(e) => self.status = e.to_string(),
                                }
                            }
                            self.draft = self.cfg.clone()
                        }
                        if ui
                            .button(if self.mixing {
                                "К клипу"
                            } else {
                                "Аудио"
                            })
                            .clicked()
                        {
                            self.show_resources = false;
                            self.editor.pause();
                            self.mixing = !self.mixing;
                            self.settings = false;
                        }
                        if ui
                            .button(if self.cfg.paused {
                                "Продолжить"
                            } else {
                                "Пауза"
                            })
                            .on_hover_text("Пауза очистит буфер")
                            .clicked()
                        {
                            self.pause()
                        }
                    });
                });
                let sample = self.resource_strip(ui);
                if self.show_resources {
                    self.resources(ui, sample, ram)
                } else if self.mixing {
                    self.mixer(ui)
                } else if self.settings {
                    self.options(ui)
                } else if self.editor.open {
                    self.editor_ui(ui)
                } else {
                    ui.horizontal(|ui| {
                        for i in self.layout.order {
                            ui.vertical(|ui| {
                                ui.set_width(339.);
                                let (rect, res) =
                                    ui.allocate_exact_size(vec2(339., 179.), egui::Sense::click());
                                ui.painter().rect_filled(rect, 7, C::from_gray(33));
                                if let Some(t) = &self.thumbs[i] {
                                    ui.painter().image(
                                        t.id(),
                                        rect.shrink2(vec2(11., 0.)),
                                        egui::Rect::from_min_max(
                                            egui::pos2(0., 0.),
                                            egui::pos2(1., 1.),
                                        ),
                                        C::WHITE,
                                    );
                                } else {
                                    ui.painter().text(
                                        rect.center(),
                                        egui::Align2::CENTER_CENTER,
                                        if !self.cfg.enabled[i] {
                                            "Выключен"
                                        } else {
                                            "Нет кадра"
                                        },
                                        egui::FontId::proportional(14.),
                                        C::GRAY,
                                    );
                                }
                                if self.chosen == i || self.chosen >= 2 {
                                    ui.painter().rect_stroke(
                                        rect,
                                        7,
                                        egui::Stroke::new(1.5, C::WHITE),
                                        egui::StrokeKind::Inside,
                                    );
                                }
                                if (ui
                                    .selectable_label(
                                        self.chosen == i,
                                        format!(
                                            "{}     •     {} fps",
                                            self.layout.names[i], self.cfg.fps[i]
                                        ),
                                    )
                                    .clicked()
                                    || res.clicked())
                                    && !self.frozen[i].0.is_empty()
                                {
                                    self.select(i)
                                }
                            });
                        }
                    });
                    ui.horizontal(|ui| {
                        if ui.button("Обновить момент").clicked() {
                            self.freeze();
                            self.follow = false
                        }
                        if ui
                            .add_enabled(
                                self.frozen.iter().all(|c| !c.0.is_empty()),
                                Button::new("Оба файла").selected(self.chosen == 2),
                            )
                            .clicked()
                        {
                            self.select(2)
                        }
                        if ui
                            .add_enabled(
                                self.frozen.iter().all(|c| !c.0.is_empty()),
                                Button::new("32:9").selected(self.chosen == 3),
                            )
                            .clicked()
                        {
                            self.select(3)
                        }
                        if ui
                            .add_enabled(self.len() > 0, Button::new("Плеер"))
                            .clicked()
                        {
                            self.edit()
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(
                                Text::new(crate::editor::stamp(self.end - self.start))
                                    .size(20.)
                                    .strong(),
                            );
                            ui.weak("Длительность");
                        });
                    });
                    let n = self.len() * 10;
                    ui.spacing_mut().slider_width = 525.;
                    ui.add_enabled_ui(n > 0, |ui| {
                        for (name, start) in [("Начало", true), ("Конец", false)] {
                            ui.horizontal(|ui| {
                                ui.add_sized([66., 22.], egui::Label::new(name));
                                let mut val = if start { self.start } else { self.end };
                                if ui
                                    .add(Slider::new(&mut val, 0..=n.max(1)).show_value(false))
                                    .changed()
                                {
                                    self.follow = false;
                                    self.tail = !start;
                                    if start {
                                        self.start = val.min(self.end.saturating_sub(1))
                                    } else {
                                        self.end = val.max(self.start + 1)
                                    }
                                    self.seek = Some(Instant::now() + Duration::from_millis(170));
                                }
                                ui.monospace(crate::editor::stamp(if start {
                                    self.start
                                } else {
                                    self.end
                                }));
                            });
                        }
                        ui.horizontal(|ui| {
                            for (secs, label) in [
                                (15, "15 с"),
                                (30, "30 с"),
                                (60, "1 мин"),
                                (180, "3 мин"),
                                (300, "5 мин"),
                            ] {
                                if ui.button(label).clicked() {
                                    self.follow = false;
                                    self.tail = false;
                                    self.end = n;
                                    self.start = n.saturating_sub(secs * 10);
                                    self.seek = Some(Instant::now())
                                }
                            }
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if action(ui, "Сохранить MP4") {
                                        self.save(&ctx, false)
                                    }
                                },
                            );
                        });
                    });
                }
                ui.separator();
                ui.horizontal(|ui| {
                    ui.weak(format!("Буфер  {} МБ", ram / 1048576));
                    let msg = if !error.is_empty() {
                        &error
                    } else if !self.protected {
                        "Не удалось скрыть панель от захвата"
                    } else {
                        &self.status
                    };
                    if msg.is_empty() {
                        let active = self
                            .engine
                            .as_ref()
                            .map(|e| e.state.lock().unwrap().errors.len())
                            .unwrap_or(0);
                        if active > 0 {
                            ui.colored_label(C::LIGHT_RED, format!("Аудио • ошибок {active}"));
                        } else {
                            ui.weak(if self.cfg.paused {
                                "Захват остановлен"
                            } else if self.cfg.sound.mic {
                                "Микрофон вкл   /   Alt + \\"
                            } else {
                                "Микрофон выкл   /   Alt + \\"
                            });
                        }
                    } else {
                        ui.label(msg.chars().take(42).collect::<String>())
                            .on_hover_text(msg);
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("Папка").clicked() {
                            let _ = std::fs::create_dir_all(output());
                            let _ = std::process::Command::new("explorer.exe")
                                .arg(output())
                                .spawn();
                        }
                        if ui.button("Выход").clicked() {
                            ctx.send_viewport_cmd(V::Close)
                        }
                    });
                });
            });
    }
    fn select(&mut self, i: usize) {
        self.follow = false;
        self.tail = false;
        let before = self.len() * 10;
        self.chosen = i;
        let after = self.len() * 10;
        self.start = after
            .saturating_sub(before - self.start)
            .min(after.saturating_sub(1));
        self.end = after.saturating_sub(before - self.end).max(self.start + 1);
        self.seek = Some(Instant::now())
    }
    fn options(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.heading("Запись экрана");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let flag = self.startup_enabled;
                let title = if flag {
                    "Выключить автозапуск"
                } else {
                    "Включить автозапуск"
                };
                if ui
                    .add_enabled(self.smoke.is_none(), Button::new(title))
                    .on_hover_text(
                        "Сразу применяется. Запись или пауза восстанавливается автоматически.",
                    )
                    .clicked()
                {
                    match startup::set(!flag) {
                        Ok(()) => {
                            self.startup_enabled = !flag;
                            self.status = if !flag {
                                "Автозапуск включён".into()
                            } else {
                                "Автозапуск выключен".into()
                            }
                        }
                        Err(e) => self.status = e.to_string(),
                    }
                }
                ui.weak(if self.startup_enabled {
                    "При входе в Windows: в трее"
                } else {
                    "Автозапуск выключен"
                });
            });
        });
        let d = &mut self.draft;
        for i in self.layout.order {
            ui.horizontal(|ui| {
                ui.checkbox(&mut d.enabled[i], &self.layout.names[i]);
                for fps in [30, 60] {
                    ui.selectable_value(&mut d.fps[i], fps, format!("{fps} fps"));
                }
            });
        }
        ui.horizontal(|ui| {
            ui.label("Качество NVENC");
            ui.add(Slider::new(&mut d.qp, 16..=32).text("QP"));
            ui.weak("Меньше — выше качество");
        });
        ui.horizontal(|ui| {
            ui.label("Быстрый откат");
            for i in self.layout.order {
                ui.selectable_value(&mut d.quick, i, &self.layout.names[i]);
            }
            ui.selectable_value(&mut d.quick, 2, "Оба файла");
            ui.selectable_value(&mut d.quick, 3, "32:9");
        });
        ui.separator();
        ui.label("Глобальные клавиши    /    Например, Alt+F8 или F10");
        for (i, s) in ["Пауза и очистка", "Быстрый откат"].iter().enumerate()
        {
            ui.horizontal(|ui| {
                ui.add_sized([150., 28.], egui::Label::new(*s));
                ui.text_edit_singleline(&mut d.binds[i]);
            });
        }
        ui.weak("Смена экрана, FPS или качества очистит историю.");
        if action(ui, "Применить") && self.smoke.is_none() {
            if !d.enabled.contains(&true)
                || (d.quick < 2 && !d.enabled[d.quick])
                || (d.quick >= 2 && !d.enabled.iter().all(|b| *b))
            {
                self.status = "Проверь экраны для быстрого отката".into();
                return;
            }
            let restart =
                d.enabled != self.cfg.enabled || d.fps != self.cfg.fps || d.qp != self.cfg.qp;
            if let Err(e) = d.save() {
                self.status = e.to_string();
                return;
            }
            self.cfg = d.clone();
            self.status = "Настройки сохранены".into();
            self.bind();
            if restart {
                self.restart()
            }
            self.settings = false;
        }
    }
}
