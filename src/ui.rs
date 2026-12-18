// This file is included into `app.rs`; it implements layout and painting only.

fn primary_button(ui: &mut egui::Ui, _p: &Palette, text: &str, fill: Color32, text_color: Color32, width: f32) -> egui::Response {
    ui.add(
        egui::Button::new(RichText::new(text).size(15.0).strong().color(text_color))
            .fill(fill)
            .stroke(Stroke::NONE)
            .corner_radius(CornerRadius::same(10))
            .min_size(Vec2::new(width, 42.0)),
    )
}

fn secondary_button(ui: &mut egui::Ui, p: &Palette, text: &str, width: f32) -> egui::Response {
    ui.add(
        egui::Button::new(RichText::new(text).size(13.5).color(p.text))
            .fill(p.card_soft)
            .stroke(Stroke::new(1.0, p.line))
            .corner_radius(CornerRadius::same(9))
            .min_size(Vec2::new(width, 32.0)),
    )
}

fn secondary_button_state(ui: &mut egui::Ui, p: &Palette, enabled: bool, text: &str, width: f32) -> egui::Response {
    let color = if enabled { p.text } else { p.muted.gamma_multiply(0.6) };
    ui.add_enabled(
        enabled,
        egui::Button::new(RichText::new(text).size(13.5).color(color))
            .fill(p.card_soft)
            .stroke(Stroke::new(1.0, p.line))
            .corner_radius(CornerRadius::same(9))
            .min_size(Vec2::new(width, 32.0)),
    )
}

fn danger_button(ui: &mut egui::Ui, p: &Palette, text: &str, width: f32) -> egui::Response {
    ui.add(
        egui::Button::new(RichText::new(text).size(13.5).strong().color(p.clip))
            .fill(p.card_soft)
            .stroke(Stroke::new(1.0, p.clip.gamma_multiply(0.55)))
            .corner_radius(CornerRadius::same(9))
            .min_size(Vec2::new(width, 32.0)),
    )
}

fn draw_pill(ui: &mut egui::Ui, _p: &Palette, text: &str, color: Color32) {
    Frame::new()
        .fill(color.gamma_multiply(0.16))
        .stroke(Stroke::new(1.0, color.gamma_multiply(0.55)))
        .corner_radius(CornerRadius::same(20))
        .inner_margin(Margin { left: 10, right: 10, top: 4, bottom: 4 })
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(11.5).strong().color(color));
        });
}

fn open_folder(path: &Path) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        std::process::Command::new("xdg-open")
            .arg(path)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("Could not open the folder: {e}"))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = path;
        Err("Opening folders is not implemented on this platform yet.".into())
    }
}

fn button_row<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    ui.allocate_ui_with_layout(
        Vec2::new(ui.available_width(), 42.0),
        Layout::right_to_left(Align::Center),
        add,
    )
    .inner
}

fn modal_window<R>(ctx: &egui::Context, p: &Palette, title: &str, width: f32, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    egui::Window::new(title)
        .collapsible(false)
        .resizable(false)
        .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
        .default_width(width)
        .frame(
            Frame::new()
                .fill(p.card)
                .stroke(Stroke::new(1.0, p.line))
                .corner_radius(CornerRadius::same(14))
                .inner_margin(Margin::same(20)),
        )
        .show(ctx, |ui| {
            ui.set_width(width - 40.0);
            add(ui)
        })
        .and_then(|inner| inner.inner)
        .expect("modal window is always shown")
}

impl RicochetApp {
    fn draw_header(&mut self, ui: &mut egui::Ui, p: &Palette, ctx: &egui::Context) {
        let mut toggle_theme = false;
        let mut show_about = false;
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.label(RichText::new(APP_NAME).font(FontId::proportional(30.0)).strong().color(p.text));
                ui.label(RichText::new("A free sound recorder by OMB.live").size(12.5).color(p.muted));
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if secondary_button(ui, p, "About", 70.0).clicked() {
                    show_about = true;
                }
                let theme_label = match self.settings.theme {
                    ThemePref::Dark => "Light theme",
                    ThemePref::Light => "Dark theme",
                };
                if secondary_button(ui, p, theme_label, 106.0).clicked() {
                    toggle_theme = true;
                }
                if self.telemetry.recording {
                    ui.label(RichText::new("Recording").size(12.5).strong().color(p.record));
                } else if self.telemetry.paused {
                    ui.label(RichText::new("Paused").size(12.5).strong().color(p.warn));
                }
            });
        });
        if toggle_theme {
            self.settings.theme = match self.settings.theme {
                ThemePref::Dark => ThemePref::Light,
                ThemePref::Light => ThemePref::Dark,
            };
            self.mark_settings_dirty();
            apply_theme(ctx, self.settings.theme);
            self.applied_theme = Some(self.settings.theme);
        }
        if show_about {
            self.modal = Modal::Message {
                title: format!("About Ricochet {VERSION}"),
                body: format!(
                    "Ricochet is a free, lightweight sound recorder built by OMB.live for the OMB development toolset and shared generously with the community.\n\nIt records locally, keeps no accounts, sends no telemetry and never uploads audio. Recordings stay on this computer until you choose to save them.\n\nLicence: MIT · {COPYRIGHT}\nWebsite: {WEBSITE}\nSource code: {REPOSITORY}\n\nBuilt with open-source Rust libraries; see THIRD_PARTY_NOTICES.md in the source repository for their licence notices."
                ),
            };
        }
    }

    fn draw_banner(&mut self, ui: &mut egui::Ui, p: &Palette) {
        let Some(banner) = self.banner.clone() else { return };
        let (fg, border) = match banner.kind {
            BannerKind::Info => (p.accent, p.accent.gamma_multiply(0.45)),
            BannerKind::Warn => (p.warn, p.warn.gamma_multiply(0.5)),
            BannerKind::Error => (p.clip, p.clip.gamma_multiply(0.55)),
        };
        let mut dismiss = false;
        Frame::new()
            .fill(fg.gamma_multiply(0.10))
            .stroke(Stroke::new(1.0, border))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin { left: 12, right: 8, top: 8, bottom: 8 })
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    let button_w = 66.0;
                    let text_w = (ui.available_width() - button_w - 6.0).max(120.0);
                    ui.allocate_ui_with_layout(
                        Vec2::new(text_w, 0.0),
                        Layout::top_down(Align::Min),
                        |ui| {
                            ui.add(
                                egui::Label::new(RichText::new(banner.text.clone()).size(13.0).color(fg))
                                    .wrap(),
                            );
                        },
                    );
                    if ui
                        .add(egui::Button::new(RichText::new("Dismiss").size(12.0).color(fg)).frame(false))
                        .clicked()
                    {
                        dismiss = true;
                    }
                });
            });
        if dismiss {
            self.banner = None;
        }
        ui.add_space(10.0);
    }

    fn draw_setup(&mut self, ui: &mut egui::Ui, p: &Palette) {
        let idle = self.state == UiState::Idle;
        let mut source_choice: Option<String> = None;
        let mut refresh = false;
        let mut toggle_preview: Option<bool> = None;
        card(p).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(RichText::new("INPUT").size(11.0).strong().color(p.muted));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let mut preview = self.settings.preview_enabled;
                    if ui
                        .add_enabled(idle, egui::Checkbox::new(&mut preview, RichText::new("Live preview").size(12.5)))
                        .on_hover_text("Hear-free input monitoring: shows the level and waveform before recording. No audio is played through speakers.")
                        .changed()
                    {
                        toggle_preview = Some(preview);
                    }
                });
            });
            ui.add_space(2.0);
            ui.horizontal(|ui| {
                let combo_w = (ui.available_width() - 104.0).max(220.0);
                let selected_label = self
                    .selected_source
                    .as_deref()
                    .and_then(|id| self.sources.iter().find(|s| s.id == id))
                    .map(|s| s.name.clone())
                    .unwrap_or_else(|| {
                        if self.sources.is_empty() {
                            "No input found".into()
                        } else {
                            "Choose an input".into()
                        }
                    });
                ui.add_enabled_ui(idle, |ui| {
                    egui::ComboBox::from_id_salt("input-source")
                        .selected_text(RichText::new(selected_label).color(p.text))
                        .width(combo_w)
                        .show_ui(ui, |ui| {
                            for s in &self.sources {
                                let label = format!(
                                    "{}{}",
                                    s.name,
                                    if s.is_default { "  ·  system default" } else { "" }
                                );
                                if ui
                                    .selectable_label(self.selected_source.as_deref() == Some(s.id.as_str()), label)
                                    .clicked()
                                {
                                    source_choice = Some(s.id.clone());
                                }
                            }
                        });
                });
                if secondary_button_state(ui, p, idle, "Refresh", 86.0).clicked() {
                    refresh = true;
                }
            });
            ui.add_space(2.0);
            if let Some(err) = self.source_error.clone() {
                ui.add(egui::Label::new(RichText::new(err).size(12.5).color(p.clip)).wrap());
            } else if let Some(cap) = self.capture.as_ref() {
                let channel_note = if cap.source_channels > 2 {
                    format!("using first 2 of {} channels", cap.source_channels)
                } else if cap.channels == 1 {
                    "mono".to_string()
                } else {
                    "stereo".to_string()
                };
                ui.label(
                    RichText::new(format!(
                        "{} · {} Hz · {}",
                        cap.backend, cap.sample_rate, channel_note
                    ))
                    .size(12.0)
                    .color(p.muted),
                );
            } else if self.sources.is_empty() {
                ui.label(
                    RichText::new("Connect a microphone or audio input, then press Refresh.")
                        .size(12.5)
                        .color(p.muted),
                );
            } else if !self.settings.preview_enabled {
                ui.label(
                    RichText::new("Live preview is off. Recording still works with the selected input.")
                        .size(12.0)
                        .color(p.muted),
                );
            }

            ui.add_space(10.0);
            ui.separator();
            ui.add_space(8.0);

            let mut gain = self.settings.gain_db;
            let mut effect = self.settings.effect;
            let mut amount_pct = self.settings.effect_amount * 100.0;
            let mut bypass = self.settings.bypass_effect;
            let mut limiter = self.settings.limiter;
            let mut noise = self.settings.noise_reduction;

            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("Gain").size(12.5).color(p.muted));
                ui.add(
                    egui::Slider::new(&mut gain, MIN_GAIN_DB..=MAX_GAIN_DB)
                        .suffix(" dB")
                        .fixed_decimals(1)
                        .step_by(0.1),
                );
                if secondary_button_state(ui, p, (gain - 0.0).abs() > 0.05, "0 dB", 56.0).clicked() {
                    gain = 0.0;
                }
                ui.add_space(8.0);
                ui.label(RichText::new("Effect").size(12.5).color(p.muted));
                egui::ComboBox::from_id_salt("effect-kind")
                    .selected_text(RichText::new(effect.label()).color(p.text))
                    .width(142.0)
                    .show_ui(ui, |ui| {
                        for kind in EffectKind::ALL {
                            ui.selectable_value(&mut effect, kind, kind.label());
                        }
                    });
                ui.add_enabled_ui(effect != EffectKind::None && !bypass, |ui| {
                    ui.add(
                        egui::Slider::new(&mut amount_pct, 0.0..=100.0)
                            .suffix(" %")
                            .fixed_decimals(0)
                            .step_by(1.0),
                    );
                });
                ui.add_enabled_ui(effect != EffectKind::None, |ui| {
                    ui.checkbox(&mut bypass, "Bypass");
                });
                ui.add_space(8.0);
                ui.checkbox(&mut limiter, "Limiter (−1 dBFS)")
                    .on_hover_text("Keeps the recorded signal below −1 dBFS. Turn off only if you need raw levels; peaks above full scale will clip on export.");
                ui.add_space(8.0);
                ui.label(RichText::new("Noise reduction").size(12.5).color(p.muted));
                egui::ComboBox::from_id_salt("noise-reduction")
                    .selected_text(RichText::new(noise.label()).color(p.text))
                    .width(92.0)
                    .show_ui(ui, |ui| {
                        for level in NoiseReduction::ALL {
                            ui.selectable_value(&mut noise, level, level.label());
                        }
                    })
                    .response
                    .on_hover_text("Basic hiss cleaner: high-pass, gentle high-shelf tuck and a downward expander that lowers noise between words. Strong may soften very quiet speech.");
            });
            ui.add_space(2.0);
            let mut desc = if effect == EffectKind::None {
                "No effect. Gain and limiter only.".to_string()
            } else if bypass {
                format!("Bypassed · {}", effect.description())
            } else {
                effect.description().to_string()
            };
            if noise != NoiseReduction::Off {
                desc.push_str("  ·  Noise reduction: ");
                desc.push_str(noise.description());
            }
            ui.label(RichText::new(desc).size(12.0).color(p.muted));

            let mut processing_changed = false;
            if (gain - self.settings.gain_db).abs() > f32::EPSILON {
                self.settings.gain_db = gain.clamp(MIN_GAIN_DB, MAX_GAIN_DB);
                processing_changed = true;
            }
            if effect != self.settings.effect {
                self.settings.effect = effect;
                processing_changed = true;
            }
            let amount = (amount_pct / 100.0).clamp(0.0, 1.0);
            if (amount - self.settings.effect_amount).abs() > f32::EPSILON {
                self.settings.effect_amount = amount;
                processing_changed = true;
            }
            if bypass != self.settings.bypass_effect {
                self.settings.bypass_effect = bypass;
                processing_changed = true;
            }
            if limiter != self.settings.limiter {
                self.settings.limiter = limiter;
                processing_changed = true;
            }
            if noise != self.settings.noise_reduction {
                self.settings.noise_reduction = noise;
                processing_changed = true;
            }
            if processing_changed {
                self.notify_processing_changed();
            }
        });
        if let Some(enabled) = toggle_preview {
            self.set_preview_enabled(enabled);
        }
        if let Some(id) = source_choice {
            self.select_source(id);
        }
        if refresh {
            self.refresh_sources(false);
        }
    }

    fn draw_waveform_canvas(&mut self, ui: &mut egui::Ui, p: &Palette, interactive: bool) {
        let height = 166.0;
        let (resp, painter) = ui.allocate_painter(
            Vec2::new(ui.available_width(), height),
            if interactive { Sense::click_and_drag() } else { Sense::hover() },
        );
        let rect = resp.rect;
        painter.rect_filled(rect, CornerRadius::same(10), p.field);
        let inner = rect.shrink2(Vec2::new(12.0, 12.0));
        let center_y = inner.center().y;
        // Subtle grid and zero line.
        for i in 1..8 {
            let x = inner.left() + inner.width() * i as f32 / 8.0;
            painter.line_segment(
                [Pos2::new(x, inner.top()), Pos2::new(x, inner.bottom())],
                Stroke::new(1.0, p.line.gamma_multiply(0.35)),
            );
        }
        painter.line_segment(
            [Pos2::new(inner.left(), center_y), Pos2::new(inner.right(), center_y)],
            Stroke::new(1.0, p.line),
        );
        let half = inner.height() * 0.5 - 3.0;
        let amp_to_y = |v: f32| center_y - v.clamp(-1.06, 1.06) * half;

        let take_view = matches!(self.state, UiState::Review | UiState::Saving | UiState::Saved);
        if take_view {
            if let Some(take) = self.take.as_ref() {
                // Fit quiet takes to the canvas so low-level recordings remain
                // readable; the peak readout still shows the true level.
                let view_scale = (take.peak_abs * 1.12).clamp(0.02, 1.06);
                let amp_to_y = |v: f32| center_y - (v / view_scale).clamp(-1.06, 1.06) * half;
                let peaks = &take.peaks;
                let editable = self.state == UiState::Review;
                let frame_at = |x: f32| -> u64 {
                    if take.frames == 0 {
                        0
                    } else {
                        let f = ((x - inner.left()) / inner.width().max(1.0)).clamp(0.0, 1.0);
                        ((f as f64) * take.frames as f64)
                            .floor()
                            .min((take.frames - 1) as f64) as u64
                    }
                };
                if !peaks.is_empty() && take.frames > 0 {
                    let bars = ((inner.width() / 2.6).floor() as usize).clamp(80, 1400);
                    let bar_w = inner.width() / bars as f32;
                    for b in 0..bars {
                        let i0 = b * peaks.len() / bars;
                        let i1 = ((b + 1) * peaks.len() / bars).max(i0 + 1).min(peaks.len());
                        let mut mn = f32::INFINITY;
                        let mut mx = f32::NEG_INFINITY;
                        for &(lo, hi) in &peaks[i0..i1] {
                            mn = mn.min(lo);
                            mx = mx.max(hi);
                        }
                        let x = inner.left() + (b as f32 + 0.5) * bar_w;
                        let mut top = amp_to_y(mx);
                        let mut bottom = amp_to_y(mn);
                        if bottom - top < 1.4 {
                            let mid = (top + bottom) * 0.5;
                            top = mid - 0.7;
                            bottom = mid + 0.7;
                        }
                        let color = if mx > 1.0 || mn < -1.0 { p.clip } else { p.wave };
                        painter.line_segment(
                            [Pos2::new(x, top), Pos2::new(x, bottom)],
                            Stroke::new((bar_w * 0.78).clamp(1.2, 2.4), color),
                        );
                    }
                }
                // Selected range overlay (Review editing).
                if let Some((a, b)) = self.selection {
                    if take.frames > 0 && b > a {
                        let x1 = inner.left() + inner.width() * (a as f32 / take.frames as f32);
                        let x2 = inner.left() + inner.width() * (b as f32 / take.frames as f32);
                        let sel_rect = egui::Rect::from_min_max(
                            Pos2::new(x1, inner.top()),
                            Pos2::new(x2, inner.bottom()),
                        );
                        painter.rect_filled(
                            sel_rect,
                            CornerRadius::same(2),
                            Color32::from_rgba_unmultiplied(p.warn.r(), p.warn.g(), p.warn.b(), 42),
                        );
                        for x in [x1, x2] {
                            painter.line_segment(
                                [Pos2::new(x, inner.top()), Pos2::new(x, inner.bottom())],
                                Stroke::new(1.5, p.warn),
                            );
                        }
                    }
                }
                // Playhead.
                let snap = &self.playback_snap;
                let frac = if take.frames > 0 {
                    (snap.position_frames as f32 / take.frames as f32).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let x = inner.left() + inner.width() * frac;
                painter.line_segment(
                    [Pos2::new(x, rect.top() + 6.0), Pos2::new(x, rect.bottom() - 6.0)],
                    Stroke::new(2.0, p.accent),
                );
                painter.circle_filled(Pos2::new(x, rect.top() + 9.0), 4.5, p.accent);
                if interactive {
                    if resp.hovered() {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                    if editable {
                        if resp.drag_started() {
                            if let Some(pos) = resp.interact_pointer_pos() {
                                let f = frame_at(pos.x);
                                self.playback.pause();
                                self.selection_anchor = Some(f);
                                self.selection = Some((f, (f + 1).min(take.frames)));
                            }
                        } else if resp.dragged() {
                            if let (Some(anchor), Some(pos)) =
                                (self.selection_anchor, resp.interact_pointer_pos())
                            {
                                let cur = frame_at(pos.x);
                                let lo = anchor.min(cur);
                                let hi = (anchor.max(cur) + 1).min(take.frames);
                                self.selection = Some((lo, hi));
                            }
                        } else if resp.drag_stopped() {
                            self.selection_anchor = None;
                            if let Some((a, b)) = self.selection {
                                if b.saturating_sub(a) <= 1 {
                                    self.selection = None;
                                } else {
                                    self.playback.seek(a);
                                }
                            }
                        } else if resp.clicked() {
                            self.selection = None;
                            self.selection_anchor = None;
                            if let Some(pos) = resp.interact_pointer_pos() {
                                let f = ((pos.x - inner.left()) / inner.width().max(1.0))
                                    .clamp(0.0, 1.0);
                                self.playback.seek(fraction_to_frame(f, take.frames));
                            }
                        }
                    } else if resp.clicked() || resp.dragged() {
                        if let Some(pos) = resp.interact_pointer_pos() {
                            let f = ((pos.x - inner.left()) / inner.width().max(1.0)).clamp(0.0, 1.0);
                            self.playback.seek(fraction_to_frame(f, take.frames));
                        }
                    }
                }
            }
            return;
        }

        // Live scope (preview, starting, recording, paused, finalizing).
        let peaks = &self.telemetry.scope_peaks;
        let visible_buckets = (PREVIEW_SECONDS * 50.0) as usize;
        let step = inner.width() / visible_buckets as f32;
        let paused = self.state == UiState::Paused;
        let right = inner.right();
        for (i, &(mn, mx)) in peaks.iter().rev().enumerate() {
            let x = right - (i as f32 + 0.5) * step;
            if x < inner.left() {
                break;
            }
            let mut top = amp_to_y(mx);
            let mut bottom = amp_to_y(mn);
            if bottom - top < 1.4 {
                let mid = (top + bottom) * 0.5;
                top = mid - 0.7;
                bottom = mid + 0.7;
            }
            let color = if mx > 1.0 || mn < -1.0 {
                p.clip
            } else if paused {
                p.wave.gamma_multiply(0.42)
            } else {
                p.wave
            };
            painter.line_segment(
                [Pos2::new(x, top), Pos2::new(x, bottom)],
                Stroke::new((step * 0.82).clamp(1.5, 2.8), color),
            );
        }
        if peaks.is_empty() {
            let (text, color) = if self.capture.is_some() {
                ("Listening for audio…", p.muted)
            } else if self.sources.is_empty() {
                ("No input source", p.muted)
            } else if !self.settings.preview_enabled && self.state == UiState::Idle {
                ("Preview off", p.muted)
            } else {
                ("Waiting for input…", p.muted)
            };
            painter.text(rect.center(), Align2::CENTER_CENTER, text, FontId::proportional(14.0), color);
        }
        if paused {
            painter.text(
                rect.center(),
                Align2::CENTER_CENTER,
                "PAUSED",
                FontId::proportional(16.0),
                p.warn,
            );
        }
        if self.state == UiState::Recording {
            let x = inner.right();
            painter.line_segment(
                [Pos2::new(x, rect.top() + 8.0), Pos2::new(x, rect.bottom() - 8.0)],
                Stroke::new(2.0, p.record),
            );
        }
    }

    fn draw_wave_card(&mut self, ui: &mut egui::Ui, p: &Palette) {
        let (pill_text, pill_color) = match self.state {
            UiState::Idle => ("READY", p.ok),
            UiState::Starting => ("STARTING", p.accent),
            UiState::Recording => ("RECORDING", p.record),
            UiState::Paused => ("PAUSED", p.warn),
            UiState::Finalizing => ("FINISHING", p.accent),
            UiState::Review => ("REVIEW", p.accent),
            UiState::Saving => ("SAVING", p.accent),
            UiState::Saved => ("SAVED", p.ok),
        };
        let (timer, subtitle) = match self.state {
            UiState::Idle => (
                format!("{} · {}", self.settings.format.label(), self.settings.preset().label()),
                if self.capture.is_some() {
                    "Live input preview — not recording".to_string()
                } else if !self.settings.preview_enabled && !self.sources.is_empty() {
                    "Preview off".to_string()
                } else if self.sources.is_empty() {
                    "No input source".to_string()
                } else {
                    "Input unavailable".to_string()
                },
            ),
            UiState::Starting => ("00:00:00.0".to_string(), "Opening a new draft…".to_string()),
            UiState::Recording => (
                format_duration(self.telemetry.frames, self.telemetry.sample_rate.max(1)),
                "Recording to a crash-safe draft".to_string(),
            ),
            UiState::Paused => (
                format_duration(self.telemetry.frames, self.telemetry.sample_rate.max(1)),
                "Paused — paused time is not part of the take".to_string(),
            ),
            UiState::Finalizing => (
                format_duration(self.telemetry.frames, self.telemetry.sample_rate.max(1)),
                "Finishing the take…".to_string(),
            ),
            UiState::Review => {
                let take = self.take.as_ref();
                (
                    take.map(|t| format_duration(t.frames, t.sample_rate)).unwrap_or_else(|| "00:00:00.0".into()),
                    "Review — click or drag the waveform to seek".to_string(),
                )
            }
            UiState::Saving => {
                let take = self.take.as_ref();
                (
                    take.map(|t| format_duration(t.frames, t.sample_rate)).unwrap_or_else(|| "00:00:00.0".into()),
                    "Encoding the final file — the draft stays safe".to_string(),
                )
            }
            UiState::Saved => {
                let take = self.take.as_ref();
                (
                    take.map(|t| format_duration(t.frames, t.sample_rate)).unwrap_or_else(|| "00:00:00.0".into()),
                    "Saved — playback stays available until you leave this screen".to_string(),
                )
            }
        };
        let interactive = matches!(self.state, UiState::Review | UiState::Saved);
        card(p).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                draw_pill(ui, p, pill_text, pill_color);
                ui.label(RichText::new(subtitle).size(12.5).color(p.muted));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(RichText::new(timer).font(FontId::monospace(22.0)).color(p.text));
                });
            });
            ui.add_space(8.0);
            self.draw_waveform_canvas(ui, p, interactive);
            ui.add_space(8.0);
            self.draw_meter_row(ui, p);
        });
    }

    fn draw_meter_row(&mut self, ui: &mut egui::Ui, p: &Palette) {
        let take_view = matches!(self.state, UiState::Review | UiState::Saving | UiState::Saved);
        let (peak, gr, clip, interrupted) = if take_view {
            let take = self.take.as_ref();
            (
                take.map(|t| t.peak_abs).unwrap_or(0.0),
                self.telemetry.limiter_gr_db,
                take.is_some_and(|t| t.peak_abs > 1.0),
                take.map(|t| t.interrupted).unwrap_or(0),
            )
        } else {
            (
                self.telemetry.peak_hold,
                self.telemetry.limiter_gr_db,
                self.telemetry.clipping,
                self.telemetry.interrupted,
            )
        };
        ui.horizontal_wrapped(|ui| {
            let peak_color = if clip { p.clip } else { p.muted };
            ui.label(RichText::new(format!("Peak {}", format_peak_db(peak))).size(12.5).color(peak_color));
            if gr < -0.05 {
                ui.label(
                    RichText::new(format!("Limiter {:.1} dB", gr))
                        .size(12.5)
                        .color(p.muted),
                );
            }
            if clip {
                ui.label(
                    RichText::new("Full-scale peaks — will clip on save")
                        .size(12.5)
                        .strong()
                        .color(p.clip),
                );
            }
            if interrupted > 0 {
                ui.label(
                    RichText::new(format!(
                        "{} interruption{}",
                        interrupted,
                        if interrupted == 1 { "" } else { "s" }
                    ))
                    .size(12.5)
                    .color(p.warn),
                );
            }
            if let Some(take) = self.take.as_ref() {
                if take_view {
                    let snap = &self.playback_snap;
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(
                            RichText::new(format!(
                                "{} / {}",
                                format_duration(snap.position_frames.min(take.frames), take.sample_rate),
                                format_duration(take.frames, take.sample_rate)
                            ))
                            .font(FontId::monospace(12.5))
                            .color(p.muted),
                        );
                    });
                }
            }
        });
    }

    fn draw_playback_row(&mut self, ui: &mut egui::Ui, p: &Palette, allow_new: bool, ctx: &egui::Context) {
        let snap = self.playback_snap.clone();
        let take_meta = self.take.as_ref().map(|t| (t.frames, t.sample_rate));
        let mut toggle_play = false;
        let mut restart = false;
        let mut volume = self.settings.playback_volume;
        let mut new_recording = false;
        ui.horizontal_wrapped(|ui| {
            let play_label = if snap.playing { "Pause" } else { "Play" };
            if primary_button(ui, p, play_label, p.accent, p.accent_text, 108.0).clicked() {
                toggle_play = true;
            }
            if secondary_button(ui, p, "Start", 86.0).clicked() {
                restart = true;
            }
            if let Some((frames, rate)) = take_meta {
                ui.label(
                    RichText::new(format!(
                        "{} / {}",
                        format_duration(snap.position_frames.min(frames), rate),
                        format_duration(frames, rate)
                    ))
                    .font(FontId::monospace(14.0))
                    .color(p.text),
                );
            }
            ui.add_space(6.0);
            ui.label(RichText::new("Playback volume").size(12.5).color(p.muted));
            let resp = ui.add(
                egui::Slider::new(&mut volume, 0.0..=1.0)
                    .custom_formatter(|v, _| format!("{:.0} %", v * 100.0))
                    .show_value(true),
            );
            if resp.changed() {
                self.settings.playback_volume = volume.clamp(0.0, 1.0);
                self.playback.set_volume(self.settings.playback_volume);
                self.mark_settings_dirty();
            }
            if allow_new {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if secondary_button(ui, p, "New recording", 124.0).clicked() {
                        new_recording = true;
                    }
                });
            }
        });
        if let Some(out) = snap.output.as_ref() {
            ui.label(RichText::new(format!("Output: {out}")).size(11.5).color(p.muted));
        } else {
            ui.label(
                RichText::new("Plays through the system default output. Input preview is stopped while reviewing.")
                    .size(11.5)
                    .color(p.muted),
            );
        }
        if let Some(err) = snap.error.as_ref() {
            ui.add(egui::Label::new(RichText::new(format!("Playback unavailable: {err}")).size(12.5).color(p.clip)).wrap());
        }
        if toggle_play {
            if snap.playing {
                self.playback.pause();
            } else {
                self.playback.play();
            }
        }
        if restart {
            self.playback.seek(0);
        }
        if new_recording {
            self.new_recording_requested(ctx);
        }
    }

    fn draw_edit_row(&mut self, ui: &mut egui::Ui, p: &Palette) {
        ui.add_space(8.0);
        ui.separator();
        ui.add_space(4.0);
        let take_meta = self.take.as_ref().map(|t| (t.frames, t.sample_rate));
        let selection = self.selection;
        let has_undo = self.edit_undo.is_some();
        let mut cut = false;
        let mut trim = false;
        let mut clear = false;
        let mut undo = false;
        ui.horizontal_wrapped(|ui| {
            if let (Some((a, b)), Some((total, rate))) = (selection, take_meta) {
                let whole = a == 0 && b >= total;
                ui.label(
                    RichText::new(format!(
                        "Selected {} – {} ({})",
                        format_duration(a.min(total), rate),
                        format_duration(b.min(total), rate),
                        format_duration(b.saturating_sub(a), rate)
                    ))
                    .size(12.5)
                    .color(p.warn),
                );
                if secondary_button_state(ui, p, !whole && b > a, "Cut selection", 112.0)
                    .on_hover_text("Remove the selected range and join the audio before and after it. One-level undo is available.")
                    .clicked()
                {
                    cut = true;
                }
                if secondary_button_state(ui, p, !whole && b > a, "Trim to selection", 132.0)
                    .on_hover_text("Keep only the selected range and remove everything before and after it.")
                    .clicked()
                {
                    trim = true;
                }
                if secondary_button(ui, p, "Clear", 64.0).clicked() {
                    clear = true;
                }
            } else {
                ui.add(
                    egui::Label::new(
                        RichText::new(
                            "Edit: drag across the waveform to select a part, then cut it out or trim to it. A click still seeks.",
                        )
                        .size(12.0)
                        .color(p.muted),
                    )
                    .wrap(),
                );
            }
            if has_undo {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if secondary_button(ui, p, "Undo last edit", 124.0).clicked() {
                        undo = true;
                    }
                });
            }
        });
        if clear {
            self.selection = None;
            self.selection_anchor = None;
        }
        if cut {
            self.cut_selection();
        } else if trim {
            self.trim_selection();
        } else if undo {
            self.undo_last_edit();
        }
    }

    fn new_recording_requested(&mut self, ctx: &egui::Context) {
        match self.state {
            UiState::Review => self.open_unsaved_modal(PendingAction::GoIdle, ctx),
            UiState::Saved => self.cleanup_saved_cache_and_idle(),
            _ => {}
        }
    }

    fn draw_transport(&mut self, ui: &mut egui::Ui, p: &Palette, ctx: &egui::Context) {
        card(p).show(ui, |ui| {
            ui.set_width(ui.available_width());
            match self.state {
                UiState::Idle => {
                    ui.horizontal(|ui| {
                        let enabled = !self.sources.is_empty() && self.selected_source.is_some();
                        let record_text_color = if enabled { p.record_text } else { p.muted };
                        let fill = if enabled { p.record } else { p.card_soft };
                        let resp = ui.add_enabled(
                            enabled,
                            egui::Button::new(RichText::new("Record").size(18.0).strong().color(record_text_color))
                                .fill(fill)
                                .stroke(Stroke::NONE)
                                .corner_radius(CornerRadius::same(12))
                                .min_size(Vec2::new(190.0, 50.0)),
                        );
                        if resp.clicked() {
                            self.begin_recording_clicked();
                        }
                        ui.add_space(4.0);
                        let hint = if self.sources.is_empty() {
                            "No input source is available."
                        } else if let Some(err) = self.source_error.as_ref() {
                            let _ = err;
                            "Fix the input above to start recording."
                        } else if !self.settings.preview_enabled {
                            "Ready. Live preview is off; recording uses the selected input."
                        } else {
                            "Ready. The waveform above shows live input, not a recording."
                        };
                        ui.add(egui::Label::new(RichText::new(hint).size(12.5).color(p.muted)).wrap());
                    });
                }
                UiState::Starting => {
                    ui.horizontal(|ui| {
                        ui.add(egui::Spinner::new().size(22.0).color(p.accent));
                        ui.label(RichText::new("Preparing a new recording…").size(14.0).color(p.text));
                    });
                }
                UiState::Recording => {
                    ui.horizontal(|ui| {
                        if primary_button(ui, p, "Stop", p.record, p.record_text, 150.0).clicked() {
                            self.request_stop(None);
                        }
                        if secondary_button(ui, p, "Pause", 112.0).clicked() {
                            self.toggle_pause();
                        }
                        ui.add(
                            egui::Label::new(
                                RichText::new("Input is locked while recording. Gain, effect and limiter can change live.")
                                    .size(12.0)
                                    .color(p.muted),
                            )
                            .wrap(),
                        );
                    });
                }
                UiState::Paused => {
                    ui.horizontal(|ui| {
                        if primary_button(ui, p, "Resume", p.accent, p.accent_text, 150.0).clicked() {
                            self.toggle_pause();
                        }
                        if danger_button(ui, p, "Stop", 112.0).clicked() {
                            self.request_stop(None);
                        }
                        ui.label(
                            RichText::new("Paused. Audio during the pause is discarded; Resume continues the same take.")
                                .size(12.0)
                                .color(p.muted),
                        );
                    });
                }
                UiState::Finalizing => {
                    ui.horizontal(|ui| {
                        ui.add(egui::Spinner::new().size(22.0).color(p.accent));
                        ui.label(RichText::new("Finishing the take and saving it to the draft folder…").size(14.0).color(p.text));
                    });
                }
                UiState::Review => {
                    self.draw_playback_row(ui, p, false, ctx);
                    self.draw_edit_row(ui, p);
                }
                UiState::Saved => self.draw_playback_row(ui, p, true, ctx),
                UiState::Saving => {}
            }
        });
    }

    fn draw_save_panel(&mut self, ui: &mut egui::Ui, p: &Palette, ctx: &egui::Context) {
        if self.state == UiState::Saving {
            card(p).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new("Saving recording").size(16.0).strong().color(p.text));
                ui.add_space(6.0);
                let progress = self.export_progress.clamp(0.0, 1.0);
                ui.add(egui::ProgressBar::new(progress).animate(true).show_percentage().fill(p.accent));
                let mut cancelling = false;
                ui.horizontal(|ui| {
                    if let Some(job) = self.export.as_ref() {
                        let target = job.final_path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                        ui.label(RichText::new(format!("Encoding {target}… The draft stays safe until this finishes.")).size(12.5).color(p.muted));
                        cancelling = job.cancel.load(Ordering::Relaxed);
                    }
                });
                ui.add_space(6.0);
                let can_cancel = self.export.as_ref().is_some_and(|j| !j.cancel.load(Ordering::Relaxed));
                if secondary_button_state(ui, p, can_cancel, if can_cancel { "Cancel export" } else { "Cancelling…" }, 132.0).clicked() {
                    if let Some(job) = self.export.as_ref() {
                        job.cancel.store(true, Ordering::Relaxed);
                    }
                    ctx.request_repaint();
                }
                let _ = cancelling;
            });
            return;
        }
        if self.state != UiState::Review {
            return;
        }
        let Some(take) = self.take.clone() else { return };
        let mut save_clicked = false;
        let mut discard_clicked = false;
        card(p).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(RichText::new("Save recording").size(16.0).strong().color(p.text));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(
                        RichText::new(format!(
                            "{} · {} · {} Hz · {}",
                            format_duration(take.frames, take.sample_rate),
                            fmt_bytes(take.size_bytes()),
                            take.sample_rate,
                            source_channels_label(take.channels)
                        ))
                        .size(12.0)
                        .color(p.muted),
                    );
                });
            });
            ui.add_space(6.0);

            ui.label(RichText::new("Folder").size(12.0).color(p.muted));
            let folder_resp = ui.add(
                egui::TextEdit::singleline(&mut self.folder_input)
                    .hint_text(default_save_folder().to_string_lossy().into_owned())
                    .desired_width(f32::INFINITY),
            );
            if folder_resp.changed() {
                self.settings.save_folder = if self.folder_input.trim().is_empty() {
                    None
                } else {
                    Some(self.folder_input.trim().to_string())
                };
                self.mark_settings_dirty();
            }
            let resolved_folder = resolve_save_folder(&self.folder_input);
            ui.label(
                RichText::new(format!("Saves to {}", resolved_folder.display()))
                    .size(11.5)
                    .color(p.muted),
            );
            ui.add_space(6.0);

            ui.horizontal(|ui| {
                ui.label(RichText::new("File name").size(12.0).color(p.muted));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(RichText::new(format!("Format: {}", self.settings.format.label())).size(12.0).color(p.muted));
                });
            });
            ui.horizontal(|ui| {
                let width = (ui.available_width() - 156.0).max(200.0);
                ui.add(
                    egui::TextEdit::singleline(&mut self.filename_input)
                        .hint_text("ricochet-recording")
                        .desired_width(width),
                );
                let mut format = self.settings.format;
                egui::ComboBox::from_id_salt("save-format")
                    .selected_text(RichText::new(format.label()).color(p.text))
                    .width(142.0)
                    .show_ui(ui, |ui| {
                        for f in Format::ALL {
                            ui.selectable_value(&mut format, f, f.label());
                        }
                    });
                if format != self.settings.format {
                    self.settings.set_format(format);
                    self.filename_input = sanitize_filename(&self.filename_input, format.extension());
                    self.mark_settings_dirty();
                }
            });
            let sanitized = sanitize_filename(&self.filename_input, self.settings.format.extension());
            ui.label(RichText::new(format!("Will be saved as {sanitized}")).size(11.5).color(p.muted));
            ui.add_space(6.0);

            let format = self.settings.format;
            let mut preset = self.settings.preset();
            let mut downmix = self.settings.downmix;
            let mut normalize = self.settings.normalize;
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("Preset").size(12.0).color(p.muted));
                egui::ComboBox::from_id_salt("save-preset")
                    .selected_text(RichText::new(preset.label()).color(p.text))
                    .width(132.0)
                    .show_ui(ui, |ui| {
                        for &kind in format.presets() {
                            ui.selectable_value(&mut preset, kind, kind.label());
                        }
                    });
                let force_mono = preset_spec(format, preset, 1).force_mono;
                ui.add_enabled_ui(take.channels > 1 && !force_mono, |ui| {
                    ui.checkbox(&mut downmix, "Downmix to mono");
                });
                if take.channels == 1 {
                    ui.label(RichText::new("Source is mono").size(11.5).color(p.muted));
                } else if force_mono {
                    ui.label(RichText::new("Voice preset always saves mono").size(11.5).color(p.muted));
                }
            });
            if preset != self.settings.preset() {
                self.settings.set_preset(preset);
                self.mark_settings_dirty();
            }
            if downmix != self.settings.downmix {
                self.settings.downmix = downmix;
                self.mark_settings_dirty();
            }
            ui.add_space(2.0);
            ui.horizontal_wrapped(|ui| {
                ui.checkbox(&mut normalize, "Normalize peak to −1 dBFS")
                    .on_hover_text("Applies a single clean gain to the saved file so its loudest peak lands at −1 dBFS. Preview playback follows this setting. Boosts are capped at +30 dB so silence is never amplified.");
                if normalize != self.settings.normalize {
                    self.settings.normalize = normalize;
                    self.mark_settings_dirty();
                    self.update_playback_normalization();
                }
                let gain = if self.settings.normalize {
                    normalization_gain(take.peak_abs)
                } else {
                    1.0
                };
                if !self.settings.normalize {
                    ui.label(RichText::new("Off — the saved peak stays as recorded.").size(11.5).color(p.muted));
                } else if take.peak_abs <= 1.0e-7 || (gain - 1.0).abs() < 1.0e-4 {
                    ui.label(RichText::new("Peak is already at or above the target; no boost applied.").size(11.5).color(p.muted));
                } else {
                    let gain_db = 20.0 * gain.log10();
                    let target = 10.0_f32.powf(NORMALIZE_TARGET_DB / 20.0);
                    let wanted = target / take.peak_abs;
                    let cap = 10.0_f32.powf(NORMALIZE_MAX_BOOST_DB / 20.0);
                    let message = if wanted > cap * 1.001 {
                        format!(
                            "Boost capped at {:+.1} dB (recorded peak {}; target −1 dBFS is not reached).",
                            gain_db,
                            format_peak_db(take.peak_abs)
                        )
                    } else {
                        format!(
                            "Applies {:+.1} dB (recorded peak {}).",
                            gain_db,
                            format_peak_db(take.peak_abs)
                        )
                    };
                    ui.label(RichText::new(message).size(11.5).color(p.muted));
                }
            });
            let preset = self.settings.preset();
            let downmix = self.settings.downmix;
            let normalize = self.settings.normalize;
            let channels = target_channels(take.channels, downmix, format, preset);
            let out_rate = target_rate(take.sample_rate, format, preset);
            let spec = preset_spec(format, preset, channels);
            let opts = ExportOptions { format, preset, downmix, normalize };
            let plan = plan_export(&take, &opts);
            let detail = match &plan {
                Ok(pl) => format!(
                    "{} · {} · {} Hz · {}",
                    spec.summary,
                    if pl.channels == 1 { "mono" } else { "stereo" },
                    pl.sample_rate,
                    if pl.sample_rate == take.sample_rate { "no resampling" } else { "resampled on export" }
                ),
                Err(_) => spec.summary.to_string(),
            };
            ui.label(RichText::new(detail).size(12.0).color(p.muted));
            if out_rate != take.sample_rate || spec.summary.contains("44.1") || spec.summary.contains("48 kHz") {
                // already reflected in detail; kept for clarity
            }
            if take.peak_abs > 1.0 {
                if normalize {
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!(
                                "This take peaked at {} (limiter off). Normalization will reduce it to −1 dBFS on save.",
                                format_peak_db(take.peak_abs)
                            ))
                            .size(12.5)
                            .color(p.muted),
                        )
                        .wrap(),
                    );
                } else {
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!(
                                "Warning: this take peaked at {} and exceeds full scale (the limiter was off). Peaks will be clipped when saving. Turn on normalization to reduce it instead.",
                                format_peak_db(take.peak_abs)
                            ))
                            .size(12.5)
                            .color(p.warn),
                        )
                        .wrap(),
                    );
                }
            }
            if let Err(e) = &plan {
                ui.add(egui::Label::new(RichText::new(e.to_string()).size(12.5).color(p.clip)).wrap());
            }
            if let Some(err) = self.last_save_error.clone() {
                ui.add(egui::Label::new(RichText::new(err).size(12.5).color(p.clip)).wrap());
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if danger_button(ui, p, "Discard", 96.0).clicked() {
                    discard_clicked = true;
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let enabled = plan.is_ok();
                    let fill = if enabled { p.accent } else { p.card_soft };
                    let text_color = if enabled { p.accent_text } else { p.muted };
                    if ui
                        .add_enabled(
                            enabled,
                            egui::Button::new(RichText::new("Save recording").size(15.0).strong().color(text_color))
                                .fill(fill)
                                .stroke(Stroke::NONE)
                                .corner_radius(CornerRadius::same(10))
                                .min_size(Vec2::new(174.0, 42.0)),
                        )
                        .clicked()
                    {
                        save_clicked = true;
                    }
                });
            });
            let _ = ctx;
        });
        if discard_clicked {
            self.open_unsaved_modal(PendingAction::GoIdle, ctx);
        }
        if save_clicked {
            self.request_save_from_panel(ctx);
        }
    }

    fn draw_saved_panel(&mut self, ui: &mut egui::Ui, p: &Palette, _ctx: &egui::Context) {
        let Some(take) = self.take.clone() else { return };
        let Some(saved_to) = take.saved_to.clone() else { return };
        let mut open = false;
        let mut new_rec = false;
        card(p).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                draw_pill(ui, p, "SAVED TO DISK", p.ok);
                ui.label(
                    RichText::new(format!(
                        "{} · {} · {} Hz · {}",
                        format_duration(take.frames, take.sample_rate),
                        fmt_bytes(take.size_bytes()),
                        take.sample_rate,
                        source_channels_label(take.channels)
                    ))
                    .size(12.0)
                    .color(p.muted),
                );
            });
            ui.add_space(4.0);
            ui.add(
                egui::Label::new(RichText::new(&saved_to).font(FontId::monospace(12.5)).color(p.text))
                    .wrap()
                    .selectable(true),
            );
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if secondary_button(ui, p, "Open folder", 112.0).clicked() {
                    open = true;
                }
                if primary_button(ui, p, "New recording", p.accent, p.accent_text, 148.0).clicked() {
                    new_rec = true;
                }
                ui.add(
                    egui::Label::new(
                        RichText::new("Playback above still uses this take. Starting a new recording removes only the temporary draft cache.")
                            .size(11.5)
                            .color(p.muted),
                    )
                    .wrap(),
                );
            });
        });
        if open {
            let parent = Path::new(&saved_to).parent().unwrap_or_else(|| Path::new("."));
            if let Err(e) = open_folder(parent) {
                self.banner = Some(Banner { kind: BannerKind::Warn, text: e });
            }
        }
        if new_rec {
            self.new_recording_requested(_ctx);
        }
    }

    fn draw_footer(&mut self, ui: &mut egui::Ui, p: &Palette) {
        ui.separator();
        ui.add_space(4.0);
        ui.with_layout(Layout::top_down(Align::Center), |ui| {
            ui.label(
                RichText::new(format!(
                    "{APP_NAME} {VERSION} · {COPYRIGHT} · MIT License · No telemetry"
                ))
                .size(11.5)
                .color(p.muted),
            );
            ui.horizontal(|ui| {
                ui.add_space(((ui.available_width() - 176.0) * 0.5).max(0.0));
                ui.hyperlink_to(RichText::new("OMB.live").size(11.5), WEBSITE);
                ui.label(RichText::new("·").size(11.5).color(p.muted));
                ui.hyperlink_to(RichText::new("Source code").size(11.5), REPOSITORY);
            });
        });
    }

    fn draw_modal(&mut self, ctx: &egui::Context, p: &Palette) {
        let modal = self.modal.clone();
        match modal {
            Modal::None => {}
            Modal::Unsaved { action, title, body } => {
                let mut save = false;
                let mut discard = false;
                let mut cancel = false;
                modal_window(ctx, p, &title, 480.0, |ui| {
                    ui.add(egui::Label::new(RichText::new(body).size(14.0).color(p.text)).wrap());
                    ui.add_space(14.0);
                    button_row(ui, |ui| {
                        if primary_button(ui, p, "Save…", p.accent, p.accent_text, 102.0).clicked() {
                            save = true;
                        }
                        if danger_button(ui, p, "Discard", 96.0).clicked() {
                            discard = true;
                        }
                        if secondary_button(ui, p, "Cancel", 88.0).clicked() {
                            cancel = true;
                        }
                    });
                });
                if save {
                    self.request_save_from_unsaved(action, ctx);
                } else if discard {
                    self.modal = Modal::None;
                    self.discard_current_and(ctx, action);
                } else if cancel {
                    self.modal = Modal::None;
                }
            }
            Modal::Overwrite { path, after, restore } => {
                let mut replace = false;
                let mut cancel = false;
                modal_window(ctx, p, "Replace existing file?", 520.0, |ui| {
                    ui.add(
                        egui::Label::new(
                            RichText::new("A file already exists at:")
                                .size(14.0)
                                .color(p.text),
                        )
                        .wrap(),
                    );
                    ui.add_space(4.0);
                    ui.add(
                        egui::Label::new(RichText::new(path.display().to_string()).font(FontId::monospace(12.5)).color(p.text))
                            .wrap()
                            .selectable(true),
                    );
                    ui.add_space(8.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new("Replacing it overwrites the existing file after the new export completes successfully.")
                                .size(13.0)
                                .color(p.muted),
                        )
                        .wrap(),
                    );
                    ui.add_space(14.0);
                    button_row(ui, |ui| {
                        if primary_button(ui, p, "Replace file", p.record, p.record_text, 124.0).clicked() {
                            replace = true;
                        }
                        if secondary_button(ui, p, "Cancel", 88.0).clicked() {
                            cancel = true;
                        }
                    });
                });
                if replace {
                    self.modal = Modal::None;
                    self.start_save(after, ctx);
                } else if cancel {
                    if let Some(action) = restore {
                        let (title, body) = match action {
                            PendingAction::CloseApp => (
                                "Save before closing?".to_string(),
                                "This recording has not been saved yet. Save it, discard it, or cancel and stay in Ricochet.".to_string(),
                            ),
                            PendingAction::GoIdle => (
                                "Save this recording?".to_string(),
                                "This recording has not been saved yet. Save it before continuing, or discard it.".to_string(),
                            ),
                        };
                        self.modal = Modal::Unsaved { action, title, body };
                    } else {
                        self.modal = Modal::None;
                    }
                }
            }
            Modal::Message { title, body } => {
                let mut close = false;
                modal_window(ctx, p, &title, 540.0, |ui| {
                    ui.add(egui::Label::new(RichText::new(body).size(13.5).color(p.text)).wrap());
                    ui.add_space(14.0);
                    button_row(ui, |ui| {
                        if primary_button(ui, p, "OK", p.accent, p.accent_text, 92.0).clicked() {
                            close = true;
                        }
                    });
                });
                if close {
                    self.modal = Modal::None;
                }
            }
            Modal::CloseWhileSaving => {
                let mut keep = false;
                let mut cancel_export = false;
                modal_window(ctx, p, "Export in progress", 480.0, |ui| {
                    ui.add(
                        egui::Label::new(
                            RichText::new("Ricochet is still encoding the final file. Closing now would cancel the export; your draft would stay safe.")
                                .size(14.0)
                                .color(p.text),
                        )
                        .wrap(),
                    );
                    ui.add_space(14.0);
                    button_row(ui, |ui| {
                        if danger_button(ui, p, "Cancel export & close", 176.0).clicked() {
                            cancel_export = true;
                        }
                        if secondary_button(ui, p, "Keep saving", 110.0).clicked() {
                            keep = true;
                        }
                    });
                });
                if keep {
                    self.modal = Modal::None;
                } else if cancel_export {
                    self.modal = Modal::None;
                    self.close_after_export_cancel = true;
                    if let Some(job) = self.export.as_ref() {
                        job.cancel.store(true, Ordering::Relaxed);
                    }
                    ctx.request_repaint();
                }
            }
            Modal::Recovery { drafts, warnings, error } => {
                let recovering = self.recovery_rx.is_some();
                let mut recover_idx: Option<usize> = None;
                let mut discard_idx: Option<usize> = None;
                let mut close = false;
                modal_window(ctx, p, "Recover drafts", 620.0, |ui| {
                    ui.add(
                        egui::Label::new(
                            RichText::new("Ricochet found recordings that were not finished or saved. They are kept privately on this computer until you decide.")
                                .size(13.5)
                                .color(p.text),
                        )
                        .wrap(),
                    );
                    if !warnings.is_empty() {
                        ui.add_space(6.0);
                        for w in &warnings {
                            ui.add(egui::Label::new(RichText::new(format!("• {w}")).size(12.0).color(p.warn)).wrap());
                        }
                    }
                    if let Some(err) = &error {
                        ui.add_space(6.0);
                        ui.add(egui::Label::new(RichText::new(err).size(12.5).color(p.clip)).wrap());
                    }
                    ui.add_space(10.0);
                    if drafts.is_empty() {
                        ui.label(RichText::new("No drafts remain.").size(13.0).color(p.muted));
                    }
                    for (i, d) in drafts.iter().enumerate() {
                        Frame::new()
                            .fill(p.card_soft)
                            .stroke(Stroke::new(1.0, p.line))
                            .corner_radius(CornerRadius::same(10))
                            .inner_margin(Margin::same(10))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    ui.vertical(|ui| {
                                        ui.label(
                                            RichText::new(format!(
                                                "{} · {}",
                                                fmt_local(d.manifest.created_unix, "%Y-%m-%d %H:%M"),
                                                format_entry_duration(d.duration_secs())
                                            ))
                                            .size(13.5)
                                            .strong()
                                            .color(p.text),
                                        );
                                        ui.label(
                                            RichText::new(format!(
                                                "{} Hz · {} · {}",
                                                d.manifest.sample_rate,
                                                source_channels_label(d.manifest.channels),
                                                fmt_bytes(d.bytes)
                                            ))
                                            .size(11.5)
                                            .color(p.muted),
                                        );
                                    });
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        if primary_button(ui, p, "Recover", p.accent, p.accent_text, 96.0).clicked() {
                                            recover_idx = Some(i);
                                        }
                                        if danger_button(ui, p, "Discard", 86.0).clicked() {
                                            discard_idx = Some(i);
                                        }
                                    });
                                });
                            });
                        ui.add_space(4.0);
                    }
                    if recovering {
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            ui.add(egui::Spinner::new().size(18.0).color(p.accent));
                            ui.label(RichText::new("Recovering draft and building its waveform…").size(13.0).color(p.text));
                        });
                    }
                    ui.add_space(12.0);
                    button_row(ui, |ui| {
                        if secondary_button_state(ui, p, !recovering, "Not now", 92.0).clicked() {
                            close = true;
                        }
                        ui.label(
                            RichText::new("“Not now” keeps drafts on disk for the next launch.")
                                .size(11.5)
                                .color(p.muted),
                        );
                    });
                });
                if let Some(i) = recover_idx {
                    if let Modal::Recovery { drafts, .. } = &self.modal {
                        if let Some(entry) = drafts.get(i).cloned() {
                            self.begin_recovery(entry, ctx);
                        }
                    }
                } else if let Some(i) = discard_idx {
                    self.discard_recovered_entry(i);
                    if let Modal::Recovery { drafts, .. } = &self.modal {
                        if drafts.is_empty() {
                            self.modal = Modal::None;
                        }
                    }
                } else if close {
                    self.modal = Modal::None;
                }
            }
        }
    }
}

impl eframe::App for RicochetApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_background(ctx);
        self.handle_shortcut(ctx);
        self.handle_close_request(ctx);
        self.update_snapshots();
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.update_snapshots();
        if self.applied_theme != Some(self.settings.theme) {
            apply_theme(&ctx, self.settings.theme);
            self.applied_theme = Some(self.settings.theme);
        }
        let p = palette(self.settings.theme);
        let modal_open = !matches!(self.modal, Modal::None);

        egui::CentralPanel::default()
            .frame(
                Frame::new()
                    .fill(p.bg)
                    .inner_margin(Margin { left: 22, right: 22, top: 14, bottom: 14 }),
            )
            .show(ui, |ui| {
                ui.add_enabled_ui(!modal_open, |ui| {
                    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                        self.draw_header(ui, &p, &ctx);
                        ui.add_space(6.0);
                        self.draw_banner(ui, &p);
                        self.draw_setup(ui, &p);
                        ui.add_space(12.0);
                        self.draw_wave_card(ui, &p);
                        ui.add_space(12.0);
                        self.draw_transport(ui, &p, &ctx);
                        if matches!(self.state, UiState::Review | UiState::Saving) {
                            ui.add_space(12.0);
                            self.draw_save_panel(ui, &p, &ctx);
                        }
                        if self.state == UiState::Saved {
                            ui.add_space(12.0);
                            self.draw_saved_panel(ui, &p, &ctx);
                        }
                        ui.add_space(12.0);
                        self.draw_footer(ui, &p);
                    });
                });
            });

        if modal_open {
            self.draw_modal(&ctx, &p);
        }
        if self.needs_fast_repaint() {
            ctx.request_repaint_after(SESSION_POLL);
        } else if self.export.is_some() {
            ctx.request_repaint_after(Duration::from_millis(60));
        }
        if self.settings_dirty_since.is_some() {
            ctx.request_repaint_after(Duration::from_millis(150));
        }
    }
}
