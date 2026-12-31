use crate::{App, metrics::Sample};
use eframe::egui::{self, Color32 as C, RichText, Ui};
fn size(bytes: f64) -> String {
    if bytes > 0. && bytes < 1048576. {
        tr_format!("{:.0} КБ", "{:.0} KB", (bytes / 1024.).max(1.))
    } else if bytes >= 1073741824. {
        tr_format!("{:.2} ГБ", "{:.2} GB", bytes / 1073741824.)
    } else {
        tr_format!("{:.0} МБ", "{:.0} MB", bytes / 1048576.)
    }
}
fn pct(v: Option<f64>) -> String {
    v.map(|n| format!("{n:.1}%")).unwrap_or_else(|| "—".into())
}
impl App {
    pub fn resource_strip(&mut self, ui: &mut Ui) -> Sample {
        let s = self
            .monitor
            .as_ref()
            .map(|m| *m.latest.lock().unwrap())
            .unwrap_or_default();
        let ram = if s.processes == 0 {
            "—".to_string()
        } else {
            size(s.ram as f64)
        };
        let fields = [
            (
                "CPU",
                pct(s.cpu),
                crate::language::tr(
                    "Rewind и его FFmpeg. Доля всей мощности процессора.",
                    "CPU usage by Rewind and its FFmpeg processes.",
                ),
            ),
            (
                "GPU",
                pct(s.gpu),
                crate::language::tr(
                    "Самый занятый движок GPU, кроме видеокодирования.",
                    "Busiest GPU engine, excluding video encoding.",
                ),
            ),
            (
                "ENC",
                pct(s.enc),
                crate::language::tr(
                    "Загрузка аппаратного кодировщика процессами Rewind.",
                    "Video encoder usage by Rewind and its FFmpeg processes.",
                ),
            ),
            (
                "RAM",
                ram,
                crate::language::tr(
                    "Сумма рабочих наборов Rewind и его FFmpeg.",
                    "Combined working sets of Rewind and its FFmpeg processes.",
                ),
            ),
            (
                "VRAM",
                s.vram.map(size).unwrap_or_else(|| "—".into()),
                crate::language::tr(
                    "Выделенная видеопамять по счётчикам Windows.",
                    "Dedicated video memory reported by Windows.",
                ),
            ),
        ];
        egui::Frame::new()
            .fill(C::from_gray(34))
            .corner_radius(7)
            .inner_margin(7)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.;
                    for (key, value, hint) in fields {
                        let r = ui.add_sized(
                            [if key.ends_with("RAM") { 127. } else { 94. }, 25.],
                            egui::Label::new(
                                egui::RichText::new(format!("{key}  {value}"))
                                    .size(13.)
                                    .color(C::from_gray(219)),
                            )
                            .sense(egui::Sense::click()),
                        );
                        if r.on_hover_text(hint).clicked() {
                            self.show_resources = !self.show_resources;
                            self.editor.pause();
                        }
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .button(if self.show_resources {
                                crate::language::tr("Назад", "Back")
                            } else {
                                crate::language::tr("Подробнее", "Details")
                            })
                            .clicked()
                        {
                            self.show_resources = !self.show_resources;
                            self.editor.pause();
                        }
                    });
                });
            });
        s
    }
    fn estimate(&self) -> Option<(f64, bool)> {
        if self.end <= self.start {
            return None;
        }
        let n = self.len();
        let duration = (self.end - self.start) as f64 / 10.;
        let mut bytes = 0.;
        let mut files = 0;
        for (i, c) in self.frozen.iter().enumerate() {
            if self.chosen < 2 && i != self.chosen {
                continue;
            }
            let base = c.0.len().checked_sub(n)?;
            let mut video = 0.;
            for k in self.start / 10..self.end.div_ceil(10) {
                let units = self.end.min((k + 1) * 10) - self.start.max(k * 10);
                video += c.0[base + k].data.len() as f64 * units as f64 / 10.;
            }
            let at = c.0[base + self.start / 10].end
                - std::time::Duration::from_millis((1000 - self.start % 10 * 100) as u64);
            let end = at + std::time::Duration::from_secs_f64(duration);
            let count = self
                .pinned
                .iter()
                .filter(|(name, data)| {
                    !self.omit.contains(*name)
                        && data.iter().any(|p| {
                            p.at < end
                                && p.at
                                    + std::time::Duration::from_secs_f64(
                                        p.samples.len() as f64 / 96000.,
                                    )
                                    > at
                        })
                })
                .count();
            if count > 0 && (files == 0 || self.chosen != 3) {
                let tracks =
                    usize::from(self.cfg.sound.mix) + count * usize::from(self.cfg.sound.stems);
                bytes += tracks as f64 * 24000. * duration;
            }
            files += 1;
            bytes += video;
        }
        Some((
            bytes,
            self.chosen == 3 || !self.start.is_multiple_of(10) || !self.end.is_multiple_of(10),
        ))
    }
    pub fn resources(&self, ui: &mut Ui, s: Sample, ram: usize) {
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(crate::language::tr(
                    "Запись в реальном времени",
                    "Live capture",
                ))
                .size(17.)
                .strong(),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.weak(format!(
                    "Rewind  +  {} FFmpeg",
                    s.processes.saturating_sub(1)
                ));
            });
        });
        for i in self.layout.order {
            egui::Frame::new().fill(C::from_gray(31)).inner_margin(10).corner_radius(7).show(ui,|ui|{
 ui.set_min_width(670.);
 let name=&self.layout.names[i];
 let Some(r)=&self.rec[i]else{ui.weak(format!("{name}    /    {}",if self.cfg.paused{crate::language::tr("Пауза","Pause")}else{crate::language::tr("Выключен","Off")}));return};
 let (seconds,bytes)=r.ring.lock().unwrap().stats();
 let stats=*r.stats.lock().unwrap();
 let fresh=stats.at.is_some_and(|t|t.elapsed().as_secs()<3);
 ui.horizontal(|ui|{
 ui.label(RichText::new(name).strong().color(C::WHITE));
 ui.with_layout(egui::Layout::right_to_left(egui::Align::Center),|ui|{
 ui.monospace(format!("{:02}:{:02} / {:02}:{:02}     {}",seconds/60,seconds%60,self.cfg.options.seconds/60,self.cfg.options.seconds%60,size(bytes as f64)));
 });
 });
 ui.add(egui::ProgressBar::new(seconds as f32/self.cfg.options.seconds as f32).desired_width(670.).desired_height(5.).fill(C::from_gray(204)));
 if fresh{
 ui.label(tr_format!("{:.1} FPS   /   {}       {:.2} Мбит/с       Пропуски  {}       Повторы  {}","{:.1} FPS   /   {}       {:.2} Mbps       Dropped  {}       Duplicated  {}",stats.fps,self.cfg.fps[i],stats.mbps,stats.drops,stats.duplicates)).on_hover_text(crate::language::tr("Выход FFmpeg за последний интервал. Пропуски и повторы с начала текущей записи.","Latest FFmpeg output interval. Dropped and duplicate frames since recording started."));
 }else{ui.weak(if stats.at.is_none(){crate::language::tr("Ожидание данных FFmpeg…","Waiting for FFmpeg…")}else{crate::language::tr("Нет свежих кадров","No recent frames")});}
 });
        }
        ui.horizontal(|ui| {
            ui.label(tr_format!(
                "Живой буфер   {}",
                "Live buffer   {}",
                size(ram as f64)
            ));
            let (audio, pcm) = self
                .engine
                .as_ref()
                .map(|engine| {
                    let state = engine.state.lock().unwrap();
                    (state.bytes, state.pcm_bytes)
                })
                .unwrap_or_default();
            ui.weak(tr_format!(
                "из них звук   {}",
                "Audio   {}",
                size(audio as f64)
            ));
            if pcm > audio {
                ui.weak(tr_format!(
                    "Экономия   {}",
                    "Saved   {}",
                    size((pcm - audio) as f64)
                ))
                .on_hover_text(tr_format!(
                    "До упаковки звук занимал {}. Все отсчёты сохраняются без потерь.",
                    "Original PCM size was {}. Every sample is preserved losslessly.",
                    size(pcm as f64)
                ));
            }
        });
        if let Some((bytes, rough)) = self.estimate() {
            ui.label(tr_format!("Выбрано   {}       Оценка экспорта   ≈ {}{}","Selected   {}       Estimated export   ≈ {}{}",crate::editor::stamp(self.end-self.start),size(bytes),if rough{crate::language::tr("   •   с перекодированием","   •   re-encoded")}else{""})).on_hover_text(crate::language::tr("Оценка по сжатым фрагментам и выбранным дорожкам. Реальный размер зависит от контейнера и кодирования.","Estimate based on compressed segments and selected audio. Actual size depends on encoding and container."));
        } else {
            ui.weak(crate::language::tr(
                "Нет выбранного фрагмента",
                "No selection",
            ));
        }
        ui.add_space(6.);
        ui.weak(crate::language::tr("Показатели относятся к Rewind и его процессам FFmpeg. Прочерк означает, что данных нет.","Metrics cover Rewind and its FFmpeg processes. A dash means data is unavailable."));
        ui.weak(crate::language::tr(
            "FPS и битрейт измеряются на выходе FFmpeg. Пропуски и повторы — с начала записи.",
            "FPS and bitrate are measured at FFmpeg output. Frame counts cover this session.",
        ));
    }
}
