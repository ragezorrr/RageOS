use crate::wm_ui::render_power_splash_pixels;
use crate::shell_ui::{compute_dock_mag_layout, dock_slot_magnification};
use super::dock::{parse_pinned_apps, serialize_pinned_apps};
use super::wallpaper::{analyze_wallpaper_dock_strip, analyze_wallpaper_top_strip};
use super::workers::parse_nmcli_wifi_list;
    use super::*;

    #[test]
    fn computes_topbar_and_dynamic_floating_dock_geometry() {
        let mut theme = RageTheme::default();
        let layout = ShellLayout::compute(&theme, Size::from((1280, 800)), 6);
        assert_eq!(layout.topbar.size.h, theme.shell.topbar_height);
        assert_eq!(layout.dock.size.h, theme.shell.dock_height);
        // 6 icons (54px) + 4 gaps (16px) + divider (24px) + 2*padding (32px) = 444px
        assert_eq!(layout.dock.size.w, 444);
        assert_eq!(layout.dock.loc.x, (1280 - 444) / 2);
        assert_eq!(layout.dock_radius, theme.geometry.dock_radius);

        theme.shell.dock_style = DockStyle::FullPanel;
        let full = ShellLayout::compute(&theme, Size::from((1280, 800)), 6);
        assert_eq!(full.dock.size.w, 1280);
        assert_eq!(full.dock.loc.x, 0);
        assert_eq!(full.dock_radius, 0.0);
    }

    #[test]
    fn toggles_control_center_and_dark_mode_on_clicks() {
        let mut theme = RageTheme::default();
        let mut shell = ShellState::new(&theme);

        // Click Control Center icon in TopBar -> opens Control Center
        let top_reg = TopBarRegions::compute(&shell.layout, &mut shell.fonts, &shell.model);
        let top_click = shell.handle_pointer_press(
            top_reg.cc_icon.x + top_reg.cc_icon.w * 0.5,
            14.0,
            false,
            &mut theme,
        );
        assert!(top_click.consumed);
        assert_eq!(shell.overlay, ActiveOverlay::ControlCenter);

        // Click Dark Mode tile inside Control Center 2x3 grid
        let reg = ControlCenterRegions::compute(&shell.layout);
        let tile_x = shell.layout.control_center.loc.x as f32 + reg.dark_mode.x + 20.0;
        let tile_y = shell.layout.control_center.loc.y as f32 + reg.dark_mode.y + 20.0;
        let cc_click = shell.handle_pointer_press(tile_x, tile_y, false, &mut theme);
        assert!(cc_click.consumed);
        assert!(cc_click.theme_changed);
        assert_eq!(theme.mode, ThemeMode::Dark);
    }

    #[test]
    fn dock_magnification_raises_cosine_bell_around_cursor() {
        let theme = RageTheme::default();
        let shell = ShellState::new(&theme);
        let first_x = shell.dock_slots[0].rect.x + 27.0 - shell.layout.dock.loc.x as f32;
        let mags = dock_slot_magnification(
            &shell.dock_slots,
            shell.layout.dock.loc.x as f32,
            54.0,
            16.0,
            1.0,
            first_x,
        );
        assert!(mags[0].1 > 1.20);
        assert!(mags[0].1 > mags[1].1);
        assert!(mags[1].1 > mags[2].1);
    }

    #[test]
    fn dock_divider_stays_centered_between_neighbors_during_magnification() {
        let theme = RageTheme::default();
        let shell = ShellState::new(&theme);
        let div_idx = shell
            .dock_slots
            .iter()
            .position(|s| s.is_divider)
            .expect("dock should contain a divider");
        assert!(div_idx > 1 && div_idx + 1 < shell.dock_slots.len());

        let dock_x = shell.layout.dock.loc.x as f32;
        let test_cases = [
            (0usize, 0.0f32),
            (0usize, 1.0f32),
            (div_idx - 2, 1.0f32),
            (div_idx - 1, 1.0f32),
            (div_idx + 1, 1.0f32),
        ];

        for (focus_idx, ramp) in test_cases {
            let slot = &shell.dock_slots[focus_idx];
            let focus_x = (slot.rect.x - dock_x) + slot.rect.w * 0.5;
            let layout = compute_dock_mag_layout(
                &shell.layout,
                &theme,
                &shell.dock_slots,
                ramp,
                focus_x,
                &[],
                0.0,
            );
            let (prev_cx, _, prev_sz) = layout.slots[div_idx - 1];
            let (div_cx, _, _) = layout.slots[div_idx];
            let (next_cx, _, next_sz) = layout.slots[div_idx + 1];

            let left_gap = div_cx - (prev_cx + prev_sz * 0.5);
            let right_gap = (next_cx - next_sz * 0.5) - div_cx;
            assert!(
                left_gap > 4.0 && right_gap > 4.0,
                "divider collapsed toward neighbor (focus={focus_idx}, ramp={ramp}): left_gap={left_gap}, right_gap={right_gap}"
            );
            assert!(
                (left_gap - right_gap).abs() < 0.01,
                "divider off-center (focus={focus_idx}, ramp={ramp}): left_gap={left_gap}, right_gap={right_gap}"
            );
        }
    }

    #[test]
    fn dock_magnify_disabled_keeps_target_zero_on_hover() {
        let mut theme = RageTheme::default();
        theme.shell.dock_magnify = false;
        let mut shell = ShellState::new(&theme);
        assert!(!shell.dock_magnify);
        let slot = &shell.dock_slots[1];
        shell.handle_pointer_motion(
            slot.rect.x + slot.rect.w * 0.5,
            slot.rect.y + slot.rect.h * 0.5,
            &theme,
            false,
        );
        assert_eq!(shell.dock_mag_target, 0.0);
    }

    #[test]
    fn dock_pinned_apps_roundtrip_and_dual_divider_for_unpinned_running() {
        let sample = ["rage-files".to_string(), "org.example.App".to_string()];
        let encoded = serialize_pinned_apps(&sample);
        assert_eq!(parse_pinned_apps(&encoded), sample);

        let theme = RageTheme::default();
        let mut shell = ShellState::new(&theme);
        assert_eq!(shell.dock_slots.iter().filter(|s| s.is_divider).count(), 1);

        shell.rebuild_dock_slots(&theme, &["firefox".to_string()]);
        assert_eq!(shell.dock_slots.iter().filter(|s| s.is_divider).count(), 2);

        shell.toggle_pin_app("firefox", &theme);
        assert!(shell.is_app_pinned("firefox"));
        assert_eq!(shell.dock_slots.iter().filter(|s| s.is_divider).count(), 1);
    }

    #[test]
    fn dock_autohide_respects_grace_dwell_and_edge_reveal() {
        let mut theme = RageTheme::default();
        theme.shell.dock_auto_hide = true;
        let mut shell = ShellState::new(&theme);
        shell.dock_last_tick = Instant::now() - Duration::from_millis(16);
        shell.handle_pointer_motion(400.0, 120.0, &theme, false);
        assert!(shell.dock_leave_at.is_some());

        // Within 260ms grace dwell, Dock does not immediately slide away
        shell.tick_animations();
        assert_eq!(shell.dock_hide_offset, 0.0);

        // After dwell expires, Dock begins hiding smoothly
        shell.dock_leave_at = Some(Instant::now() - Duration::from_millis(300));
        shell.dock_last_tick = Instant::now() - Duration::from_millis(20);
        shell.tick_animations();
        assert!(shell.dock_hide_offset > 0.0);

        // Moving pointer to bottom 2px edge reveals Dock cleanly
        shell.dock_hide_offset = 80.0;
        shell.handle_pointer_motion(400.0, (shell.output_size.h - 1) as f32, &theme, false);
        shell.dock_last_tick = Instant::now() - Duration::from_millis(20);
        shell.tick_animations();
        assert!(shell.dock_hide_offset < 80.0);
    }

    #[test]
    fn dock_launch_bounce_only_triggers_for_unrunning_apps_and_stops_on_map() {
        let mut theme = RageTheme::default();
        let mut shell = ShellState::new(&theme);
        let slot = shell.dock_slots[1].clone();
        let cx = slot.rect.x + slot.rect.w * 0.5;
        let cy = slot.rect.y + slot.rect.h * 0.5;

        let press = shell.handle_pointer_press(cx, cy, false, &mut theme);
        assert!(press.consumed && press.dock_click_app_id.is_none());
        let click = shell
            .handle_pointer_release(&mut theme)
            .expect("pinned click releases to launch/focus");
        assert_eq!(click.dock_click_app_id.as_deref(), Some("rage-files"));
        assert!(shell.dock_bounces.get("rage-files").is_some_and(|b| b.launching));

        // When window maps, rebuild stops launch flag cleanly to finish current hop
        shell.rebuild_dock_slots(&theme, &["rage-files".to_string()]);
        assert!(shell.dock_bounces.get("rage-files").is_some_and(|b| !b.launching));

        // Clicking an already-running app does not re-trigger launch bounce
        shell.dock_bounces.clear();
        shell.handle_pointer_press(cx, cy, false, &mut theme);
        let click2 = shell
            .handle_pointer_release(&mut theme)
            .expect("running pinned click releases to focus");
        assert_eq!(click2.dock_click_app_id.as_deref(), Some("rage-files"));
        assert!(!shell.dock_bounces.contains_key("rage-files"));
    }

    #[test]
    fn polkit_prompt_handles_password_typing_submit_and_escape_cancel() {
        let theme = RageTheme::default();
        let mut shell = ShellState::new(&theme);
        shell.open_polkit_prompt(
            "ck-1".into(),
            "anc".into(),
            "org.freedesktop.policykit.exec".into(),
            "Authentication is needed to run a privileged command".into(),
        );
        assert_eq!(shell.overlay, ActiveOverlay::PolkitAuth);

        assert!(shell.handle_overlay_key(keysyms::KEY_a.into(), Some('s')));
        assert!(shell.handle_overlay_key(keysyms::KEY_b.into(), Some('e')));
        assert!(shell.handle_overlay_key(keysyms::KEY_c.into(), Some('c')));
        assert!(shell.handle_overlay_key(keysyms::KEY_Return.into(), None));
        assert_eq!(
            shell.take_polkit_submit(),
            Some(("ck-1".into(), "sec".into()))
        );

        // Wrong password clears entry and exposes retry error without closing dialog
        assert!(!shell.complete_polkit_auth("ck-1", false));
        assert_eq!(shell.overlay, ActiveOverlay::PolkitAuth);
        let p = shell.polkit_prompt.as_ref().unwrap();
        assert!(p.password.is_empty());
        assert!(p.error.is_some());

        // Escape cancels prompt cleanly
        assert!(shell.handle_overlay_key(keysyms::KEY_Escape.into(), None));
        assert_eq!(shell.overlay, ActiveOverlay::None);
        assert_eq!(shell.take_polkit_cancel(), Some("ck-1".into()));
    }

    #[test]
    fn topbar_respects_visibility_flags_and_12h_clock() {
        let mut theme = RageTheme::default();
        theme.prefs.show_battery = false;
        theme.prefs.show_wifi = false;
        theme.prefs.show_search = false;
        theme.prefs.clock_24h = false;

        let shell = ShellState::new(&theme);
        assert!(!shell.model.show_battery);
        assert!(!shell.model.show_wifi);
        assert!(!shell.model.show_search);
        assert!(!shell.model.clock_24h);
        assert!(
            shell.model.clock_text.ends_with(" AM") || shell.model.clock_text.ends_with(" PM"),
            "expected 12h clock suffix, got {}",
            shell.model.clock_text
        );

        let mut fonts = FontCache::new();
        let reg = crate::shell_ui::TopBarRegions::compute(&shell.layout, &mut fonts, &shell.model);
        assert_eq!(reg.batt_icon.w, 0.0);
        assert_eq!(reg.wifi_icon.w, 0.0);
        assert_eq!(reg.search_icon.w, 0.0);
        assert!(reg.cc_icon.w > 0.0);
    }

    #[test]
    fn notification_history_dnd_and_center_actions() {
        let mut theme = RageTheme::default();
        let mut shell = ShellState::new(&theme);

        // Under DND, notification still enters history for Notification Center without popping a toast
        shell.model.dnd_enabled = true;
        shell.push_notification(
            11,
            "rage-files".into(),
            "Copy Complete".into(),
            "3 files copied".into(),
            vec!["open".into(), "Open".into()],
        );
        assert!(shell.toasts.is_empty());
        assert_eq!(shell.notif_history.len(), 1);
        assert_eq!(shell.model.notif_unread_count, 1);

        // Normal notification shows a toast with clickable action button
        shell.model.dnd_enabled = false;
        shell.push_notification(
            12,
            "rage-updater".into(),
            "Updates Ready".into(),
            "4 packages available".into(),
            vec!["view".into(), "View".into()],
        );
        assert_eq!(shell.toasts.len(), 1);
        assert_eq!(shell.notif_history.len(), 2);

        let r = shell.toast_rect(0);
        let t0 = &shell.toasts[0];
        let toast_reg = ToastHitRegions::compute(
            r,
            t0.body_lines.len(),
            t0.actions.len(),
            t0.progress.is_some(),
            t0.thumbnail.is_some(),
            t0.expire_ms > 0,
        );
        let ab = toast_reg.action_btns.first().copied().expect("toast action hitbox");
        let click = shell.handle_pointer_press(ab.x + 8.0, ab.y + 8.0, false, &mut theme);
        assert!(click.consumed);
        assert!(!shell.toasts.iter().any(|t| !t.exiting));
        assert_eq!(
            shell.take_notif_actions(),
            vec![NotifShellCommand::InvokeAction {
                id: 12,
                action_key: "view".into()
            }]
        );

        // Open Notification Center via TopBar Clock and clear remaining history
        let mut fonts = FontCache::new();
        let tb = TopBarRegions::compute(&shell.layout, &mut fonts, &shell.model);
        shell.handle_pointer_press(tb.clock_btn.x + 6.0, tb.clock_btn.y + 8.0, false, &mut theme);
        assert_eq!(shell.overlay, ActiveOverlay::NotificationCenter);

        let nc = NotificationCenterRegions::compute(
            &shell.layout,
            shell.model.dnd_enabled,
            &shell.notif_history,
            &shell.nc_expanded_groups,
            shell.nc_scroll_y,
        );
        let cx = shell.layout.notification_center.loc.x as f32 + nc.clear_btn.x + 6.0;
        let cy = shell.layout.notification_center.loc.y as f32 + nc.clear_btn.y + 6.0;
        shell.handle_pointer_press(cx, cy, false, &mut theme);
        assert!(shell.notif_history.is_empty());
        assert_eq!(
            shell.take_notif_actions(),
            vec![NotifShellCommand::Dismiss { id: 11, reason: 2 }]
        );
    }

    #[test]
    fn critical_urgency_bypasses_dnd_and_persists() {
        let theme = RageTheme::default();
        let mut shell = ShellState::new(&theme);
        shell.model.dnd_enabled = true;
        shell.push_notification_record(NotificationRecord {
            id: 21,
            app_name: "System".into(),
            summary: "Critical Battery".into(),
            body: "3% remaining".into(),
            urgency: 2,
            expire_timeout: 5000,
            ..NotificationRecord::default()
        });
        assert_eq!(shell.toasts.len(), 1);
        assert_eq!(shell.toasts[0].expire_ms, 0);

        // Simulated aging beyond normal 5s should NOT expire a critical banner.
        shell.toasts[0].last_tick = Instant::now() - Duration::from_secs(10);
        shell.tick_animations();
        assert_eq!(shell.toasts.len(), 1);
        assert!(!shell.toasts[0].exiting);
    }

    #[test]
    fn hover_pauses_expiry_and_transient_emits_expired_dismiss() {
        let theme = RageTheme::default();
        let mut shell = ShellState::new(&theme);
        shell.push_notification_record(NotificationRecord {
            id: 31,
            app_name: "Volume".into(),
            summary: "Transient".into(),
            body: "Muted".into(),
            transient: true,
            expire_timeout: 2000,
            ..NotificationRecord::default()
        });
        assert!(shell.notif_history.is_empty());
        assert_eq!(shell.toasts.len(), 1);

        // Hover over toast -> pointer motion sets hovered and tick does not advance elapsed_ms.
        let r = shell.toast_rect(0);
        shell.handle_pointer_motion(r.x + 20.0, r.y + 20.0, &theme, false);
        assert!(shell.toasts[0].hovered);
        shell.toasts[0].last_tick = Instant::now() - Duration::from_secs(4);
        shell.tick_animations();
        assert_eq!(shell.toasts.len(), 1);
        assert!(!shell.toasts[0].exiting);

        // Leave toast -> elapsed_ms accumulates past expire_ms -> begins exit animation & queues Dismiss(reason=1).
        shell.handle_pointer_motion(10.0, 10.0, &theme, false);
        assert!(!shell.toasts[0].hovered);
        shell.toasts[0].elapsed_ms = 2100.0;
        shell.toasts[0].last_tick = Instant::now() - Duration::from_millis(50);
        shell.tick_animations();
        assert!(shell.toasts[0].exiting);
        assert_eq!(
            shell.take_notif_actions(),
            vec![NotifShellCommand::Dismiss { id: 31, reason: 1 }]
        );
        // Advancing slide-out animation removes the expired toast cleanly.
        for _ in 0..40 {
            if shell.toasts.is_empty() {
                break;
            }
            shell.toasts[0].last_tick = Instant::now() - Duration::from_millis(32);
            shell.tick_animations();
        }
        assert!(shell.toasts.is_empty());
    }

    #[test]
    fn multi_action_default_resident_and_focus_fallback() {
        let mut theme = RageTheme::default();
        let mut shell = ShellState::new(&theme);
        shell.push_notification_record(NotificationRecord {
            id: 41,
            app_name: "rage-files".into(),
            desktop_entry: "org.rageos.Files.desktop".into(),
            summary: "Archive".into(),
            body: "Done".into(),
            resident: true,
            actions: vec![
                "default".into(),
                "".into(),
                "open".into(),
                "Open".into(),
                "reveal".into(),
                "Show".into(),
                "copy".into(),
                "Copy".into(),
                "ignored".into(),
                "Extra".into(),
            ],
            ..NotificationRecord::default()
        });
        assert_eq!(shell.toasts[0].actions.len(), 3);
        assert_eq!(shell.toasts[0].default_action.as_deref(), Some("default"));

        let r = shell.toast_rect(0);
        let t0 = &shell.toasts[0];
        let reg = ToastHitRegions::compute(
            r,
            t0.body_lines.len(),
            t0.actions.len(),
            t0.progress.is_some(),
            t0.thumbnail.is_some(),
            t0.expire_ms > 0,
        );
        // Click 2nd pill ("reveal") -> resident keeps toast & history intact.
        let click2 = shell.handle_pointer_press(
            reg.action_btns[1].x + 6.0,
            reg.action_btns[1].y + 6.0,
            false,
            &mut theme,
        );
        assert!(click2.consumed);
        assert!(!shell.toasts[0].exiting);
        assert_eq!(
            shell.take_notif_actions(),
            vec![NotifShellCommand::InvokeAction {
                id: 41,
                action_key: "reveal".into()
            }]
        );

        // Click card body -> fires default action while resident still holds banner.
        let click_body = shell.handle_pointer_press(r.x + 24.0, r.y + 24.0, false, &mut theme);
        assert!(click_body.consumed);
        assert!(!shell.toasts[0].exiting);
        assert_eq!(
            shell.take_notif_actions(),
            vec![NotifShellCommand::InvokeAction {
                id: 41,
                action_key: "default".into()
            }]
        );

        // Click close button -> starts exit animation and sends Dismiss(reason=2).
        let click_close = shell.handle_pointer_press(
            reg.close_btn.x + 4.0,
            reg.close_btn.y + 4.0,
            false,
            &mut theme,
        );
        assert!(click_close.consumed);
        assert!(shell.toasts[0].exiting);
        assert_eq!(
            shell.take_notif_actions(),
            vec![NotifShellCommand::Dismiss { id: 41, reason: 2 }]
        );

        // Notification without default action focuses desktop_entry app on body click.
        shell.push_notification_record(NotificationRecord {
            id: 42,
            app_name: "Files".into(),
            desktop_entry: "org.rageos.Files.desktop".into(),
            summary: "Copy".into(),
            body: "Finished".into(),
            ..NotificationRecord::default()
        });
        let r2 = shell.toast_rect(shell.toasts.len() - 1);
        let click_focus = shell.handle_pointer_press(r2.x + 20.0, r2.y + 20.0, false, &mut theme);
        assert_eq!(click_focus.focus_app_id.as_deref(), Some("org.rageos.Files"));
    }

    #[test]
    fn wrap_notification_body_wraps_and_elides_cleanly() {
        let mut fonts = FontCache::new();
        let text = "Extracted twelve archive entries cleanly into Documents folder\nReady to inspect next batch of files";
        let lines = crate::shell_ui::wrap_notification_body(&mut fonts, text, 190.0, 12.0, 2);
        assert_eq!(lines.len(), 2);
        assert!(!lines[0].is_empty());
        assert!(lines[1].ends_with("..."));
    }

    #[test]
    fn notification_card_height_grows_for_multiline_progress_and_actions() {
        let mut fonts = FontCache::new();
        let (_, compact_h) = compute_notification_body_and_height(
            &mut fonts,
            TOAST_WIDTH,
            "Short msg",
            0,
            false,
            false,
            2,
            true,
        );
        let (wrapped, rich_h) = compute_notification_body_and_height(
            &mut fonts,
            TOAST_WIDTH,
            "Long transfer message that definitely wraps across two visible lines in toast",
            2,
            true,
            true,
            2,
            true,
        );
        assert_eq!(wrapped.len(), 2);
        assert!(rich_h > compact_h + 30.0, "compact={compact_h}, rich={rich_h}");
    }

    #[test]
    fn toast_animations_slide_in_reflow_and_slide_out_on_rmb_dismiss() {
        let mut theme = RageTheme::default();
        let mut shell = ShellState::new(&theme);
        shell.push_notification_record(NotificationRecord {
            id: 101,
            app_name: "Files".into(),
            summary: "First".into(),
            body: "Done".into(),
            ..NotificationRecord::default()
        });
        shell.push_notification_record(NotificationRecord {
            id: 102,
            app_name: "Files".into(),
            summary: "Second".into(),
            body: "Downloading update package\nSecond line of text".into(),
            actions: vec!["open".into(), "Open".into()],
            ..NotificationRecord::default()
        });
        assert!(shell.toasts[0].anim_x > 100.0);
        // Settle slide-in animation.
        for _ in 0..40 {
            for t in &mut shell.toasts {
                t.last_tick = Instant::now() - Duration::from_millis(24);
            }
            if !shell.tick_animations() {
                break;
            }
        }
        assert!(shell.toasts.iter().all(|t| t.anim_x.abs() < 1.0));
        let second_y_before = shell.toasts[1].anim_y;
        assert!(second_y_before > shell.toasts[0].anim_y + 60.0);

        // Right-click first toast triggers smooth slide-out and emits Dismiss(reason=2).
        let r0 = shell.toast_rect(0);
        let rmb = shell.handle_pointer_press(r0.x + 20.0, r0.y + 20.0, true, &mut theme);
        assert!(rmb.consumed);
        assert!(shell.toasts[0].exiting);
        assert_eq!(
            shell.take_notif_actions(),
            vec![NotifShellCommand::Dismiss { id: 101, reason: 2 }]
        );

        // Advancing ticks removes exited card and smoothly reflows second card upward to y0.
        for _ in 0..50 {
            for t in &mut shell.toasts {
                t.last_tick = Instant::now() - Duration::from_millis(24);
            }
            shell.tick_animations();
        }
        assert_eq!(shell.toasts.len(), 1);
        assert_eq!(shell.toasts[0].id, 102);
        assert!(shell.toasts[0].anim_y < second_y_before - 40.0);
    }

    #[test]
    fn notification_center_grouping_expand_collapse_and_scrolling() {
        let mut theme = RageTheme::default();
        let mut shell = ShellState::new(&theme);
        for (id, app, sum) in [
            (201, "Files", "Copy 1"),
            (202, "Files", "Copy 2"),
            (203, "Files", "Copy 3"),
            (204, "Store", "Update 1"),
            (205, "Store", "Update 2"),
            (206, "System", "Low Disk"),
            (207, "Monitor", "High CPU"),
            (208, "Terminal", "Build Finished"),
        ] {
            shell.push_notification_record(NotificationRecord {
                id,
                app_name: app.into(),
                summary: sum.into(),
                body: "Details line for scrollable Notification Center testing".into(),
                ..NotificationRecord::default()
            });
        }
        shell.overlay = ActiveOverlay::NotificationCenter;
        let reg0 = NotificationCenterRegions::compute(
            &shell.layout,
            shell.model.dnd_enabled,
            &shell.notif_history,
            &shell.nc_expanded_groups,
            shell.nc_scroll_y,
        );
        // 5 distinct apps -> 2 collapsed stacks + 3 single cards
        assert_eq!(reg0.entries.len(), 5);
        assert!(matches!(
            reg0.entries.iter().find(|e| matches!(e, NcRegionEntry::CollapsedStack { app_key, .. } if app_key == "files")),
            Some(NcRegionEntry::CollapsedStack { indices, .. }) if indices.len() == 3
        ));

        // Clicking collapsed Files stack expands it into GroupHeader + 3 Single items
        let nc_rect = shell.layout.notification_center_rect_for(
            shell.model.dnd_enabled,
            &shell.notif_history,
            &shell.nc_expanded_groups,
        );
        let files_card = reg0
            .entries
            .iter()
            .find_map(|e| match e {
                NcRegionEntry::CollapsedStack { app_key, card, .. } if app_key == "files" => Some(*card),
                _ => None,
            })
            .unwrap();
        let expand_click = shell.handle_pointer_press(
            nc_rect.loc.x as f32 + files_card.x + 24.0,
            nc_rect.loc.y as f32 + files_card.y + 24.0,
            false,
            &mut theme,
        );
        assert!(expand_click.consumed);
        assert!(shell.nc_expanded_groups.contains("files"));

        // Expanded list exceeds NC viewport height and scrolls cleanly on wheel events
        assert!(shell.handle_pointer_axis(16.0));
        assert!(shell.nc_scroll_y > 0.0);

        // Scroll back to top and click Clear on Files GroupHeader to dismiss all 3 Files items
        shell.nc_scroll_y = 0.0;
        let reg1 = NotificationCenterRegions::compute(
            &shell.layout,
            shell.model.dnd_enabled,
            &shell.notif_history,
            &shell.nc_expanded_groups,
            shell.nc_scroll_y,
        );
        let clear_files_btn = reg1
            .entries
            .iter()
            .find_map(|e| match e {
                NcRegionEntry::GroupHeader { app_key, clear_btn, .. } if app_key == "files" => {
                    Some(*clear_btn)
                }
                _ => None,
            })
            .unwrap();
        let nc_rect1 = shell.layout.notification_center_rect_for(
            shell.model.dnd_enabled,
            &shell.notif_history,
            &shell.nc_expanded_groups,
        );
        shell.handle_pointer_press(
            nc_rect1.loc.x as f32 + clear_files_btn.x + 8.0,
            nc_rect1.loc.y as f32 + clear_files_btn.y + 8.0,
            false,
            &mut theme,
        );
        assert_eq!(shell.notif_history.len(), 5);
        assert_eq!(shell.take_notif_actions().len(), 3);
    }

    #[test]
    fn notification_center_dnd_toggle_and_lockscreen_privacy_and_muted_app() {
        let mut theme = RageTheme::default();
        let mut shell = ShellState::new(&theme);
        shell.overlay = ActiveOverlay::NotificationCenter;
        let nc_rect = shell.layout.notification_center_rect_for(
            shell.model.dnd_enabled,
            &shell.notif_history,
            &shell.nc_expanded_groups,
        );
        let reg = NotificationCenterRegions::compute(
            &shell.layout,
            shell.model.dnd_enabled,
            &shell.notif_history,
            &shell.nc_expanded_groups,
            shell.nc_scroll_y,
        );
        let dnd_click = shell.handle_pointer_press(
            nc_rect.loc.x as f32 + reg.dnd_btn.x + 8.0,
            nc_rect.loc.y as f32 + reg.dnd_btn.y + 8.0,
            false,
            &mut theme,
        );
        assert_eq!(dnd_click.dnd_changed, Some(true));
        assert!(shell.model.dnd_enabled);
        shell.model.dnd_enabled = false;
        shell.overlay = ActiveOverlay::None;

        // Per-app mute silences normal banners while preserving Critical & history
        shell.muted_notif_apps = vec!["store".into()];
        shell.push_notification_record(NotificationRecord {
            id: 301,
            app_name: "Software Store".into(),
            desktop_entry: "org.rageos.Store".into(),
            summary: "Promo".into(),
            body: "Muted banner".into(),
            ..NotificationRecord::default()
        });
        assert!(shell.toasts.is_empty());
        assert_eq!(shell.notif_history.len(), 1);

        shell.push_notification_record(NotificationRecord {
            id: 302,
            app_name: "Software Store".into(),
            desktop_entry: "org.rageos.Store".into(),
            summary: "Security Patch".into(),
            body: "Important fix".into(),
            urgency: 2,
            ..NotificationRecord::default()
        });
        assert_eq!(shell.toasts.len(), 1);
        shell.toasts.clear();

        // LockScreen mode 1 (Private) redacts toast content while keeping full history intact
        shell.muted_notif_apps.clear();
        shell.overlay = ActiveOverlay::LockScreen;
        shell.model.notif_lockscreen = true;
        shell.model.notif_lockscreen_mode = 1;
        shell.push_notification_record(NotificationRecord {
            id: 303,
            app_name: "Mail".into(),
            summary: "Private Message".into(),
            body: "Secret code 4910".into(),
            actions: vec!["reply".into(), "Reply".into()],
            progress: 50,
            ..NotificationRecord::default()
        });
        assert_eq!(shell.toasts.len(), 1);
        assert_eq!(shell.toasts[0].summary, "Notification");
        assert_eq!(shell.toasts[0].body, "Unlock to view notification");
        assert!(shell.toasts[0].actions.is_empty());
        assert!(shell.toasts[0].progress.is_none());
        assert_eq!(shell.notif_history[0].summary, "Private Message");
    }

    #[test]
    fn notification_sound_honors_suppress_hint_low_urgency_and_app_rules() {
        let theme = RageTheme::default();
        let mut shell = ShellState::new(&theme);
        shell.model.notif_sound = true;
        shell.model.dnd_enabled = false;

        // Regular normal notification plays system chime
        assert!(shell.should_play_notification_sound("org.rageos.Files", "Files", 1, false, true));
        // Updated existing toast does not double-chime
        assert!(!shell.should_play_notification_sound("org.rageos.Files", "Files", 1, false, false));
        // App passing FreeDesktop suppress-sound hint silences server chime
        assert!(!shell.should_play_notification_sound("org.example.Chat", "Chat", 1, true, true));
        // Low-urgency notifications remain silent
        assert!(!shell.should_play_notification_sound("org.rageos.Files", "Files", 0, false, true));
        // App listed in silent_notif_apps suppresses server chime even without hint
        shell.silent_notif_apps = vec!["web-browser".into(), "chatclient".into()];
        assert!(!shell.should_play_notification_sound("web-browser", "Web Browser", 1, false, true));
        assert!(!shell.should_play_notification_sound("", "Chat Client", 1, false, true));
    }

    #[test]
    fn screenshot_region_drag_commits_crop_and_uses_crosshair_cursor() {
        let mut theme = RageTheme::default();
        let mut shell = ShellState::new(&theme);
        shell.begin_screenshot_select(
            ScreenshotSelectMode::Region,
            "region-test.png".into(),
            false,
        );
        assert_eq!(shell.overlay, ActiveOverlay::ScreenshotSelect);

        assert!(shell.handle_pointer_motion(120.0, 180.0, &theme, false));
        assert_eq!(
            shell.effective_cursor_shape(&theme, &CursorImageStatus::default_named(), false),
            Some(CursorShape::Crosshair)
        );

        let press = shell.handle_pointer_press_masked(120.0, 180.0, false, &mut theme, false);
        assert!(press.consumed);
        assert!(shell.handle_pointer_motion(420.0, 380.0, &theme, false));
        shell.handle_pointer_release(&mut theme);

        // Release locks an adjustable selection box with 8 handles instead of immediately closing.
        assert_eq!(shell.overlay, ActiveOverlay::ScreenshotSelect);
        let locked = shell
            .screenshot_select
            .as_ref()
            .and_then(|s| s.locked_rect)
            .expect("release should lock adjustable region");
        assert_eq!(locked, Rect::new(120.0, 180.0, 300.0, 200.0));

        // Hover bottom-right handle -> ResizeNWSE cursor, drag +50x+30, nudge right +2px.
        assert!(shell.handle_pointer_motion(420.0, 380.0, &theme, false));
        assert_eq!(
            shell.effective_cursor_shape(&theme, &CursorImageStatus::default_named(), false),
            Some(CursorShape::ResizeNWSE)
        );
        shell.handle_pointer_press_masked(420.0, 380.0, false, &mut theme, false);
        shell.handle_pointer_motion(470.0, 410.0, &theme, false);
        shell.handle_pointer_release(&mut theme);
        assert!(shell.handle_overlay_key(keysyms::KEY_Right.into(), None));

        // Enter commits final adjusted crop.
        assert!(shell.handle_overlay_key(keysyms::KEY_Return.into(), None));
        assert_eq!(shell.overlay, ActiveOverlay::None);
        let done = shell
            .take_completed_screenshot()
            .expect("Enter should commit adjusted region");
        assert_eq!(done.path, "region-test.png");
        assert!(!done.include_pointer);
        assert_eq!(done.crop, Some(Rect::new(122.0, 180.0, 350.0, 230.0)));
    }

    #[test]
    fn screenshot_select_hud_buttons_options_and_preview_drag_work() {
        let mut theme = RageTheme::default();
        let mut shell = ShellState::new(&theme);
        shell.begin_screenshot_select(
            ScreenshotSelectMode::Region,
            "hud-test.png".into(),
            false,
        );
        let wf = shell.output_size.w as f32;
        let hf = shell.output_size.h as f32;
        let tb = ScreenshotToolbarRegions::compute(wf, hf);
        assert!(tb.close_pill.x > tb.bar.x + tb.bar.w);

        // Open Options popover menu over the toolbar and toggle ClipboardOnly + Show Mouse Pointer.
        let open_opt = shell.handle_pointer_press_masked(
            tb.options_btn.x + 8.0,
            tb.options_btn.y + 8.0,
            false,
            &mut theme,
            false,
        );
        assert!(open_opt.consumed);
        assert!(shell.screenshot_select.as_ref().unwrap().options_open);

        let menu = ScreenshotOptionsMenu::compute(
            wf,
            &tb,
            shell.screenshot_select.as_ref().unwrap(),
        );
        let clip_row = menu
            .entries
            .iter()
            .find(|e| e.action == Some(ScreenshotOptionAction::SaveTarget(ScreenshotSaveTarget::ClipboardOnly)))
            .unwrap();
        let ptr_row = menu
            .entries
            .iter()
            .find(|e| e.action == Some(ScreenshotOptionAction::ToggleShowPointer))
            .unwrap();

        assert!(shell
            .handle_pointer_press_masked(clip_row.row_rect.x + 12.0, clip_row.row_rect.y + 8.0, false, &mut theme, false)
            .consumed);
        assert!(shell
            .handle_pointer_press_masked(ptr_row.row_rect.x + 12.0, ptr_row.row_rect.y + 8.0, false, &mut theme, false)
            .consumed);

        // Switch mode to Screen (Fullscreen) via segmented pill, then click Capture.
        assert!(shell
            .handle_pointer_press_masked(tb.fullscreen_btn.x + 8.0, tb.fullscreen_btn.y + 8.0, false, &mut theme, false)
            .consumed);
        assert!(shell
            .handle_pointer_press_masked(tb.capture_btn.x + 8.0, tb.capture_btn.y + 8.0, false, &mut theme, false)
            .consumed);
        let done = shell.take_completed_screenshot().expect("fullscreen capture");
        assert_eq!(done.crop, None);
        assert_eq!(done.save_target, ScreenshotSaveTarget::ClipboardOnly);
        assert!(done.include_pointer);

        // Short click on Quick Preview thumbnail (<6px) still opens `--edit <path>`.
        let shot_path = std::env::temp_dir().join("rage_shot_preview_test.png");
        shell.show_screenshot_preview(shot_path.clone(), true);
        let card = shell.screenshot_preview_rect();
        let reg = ScreenshotPreviewRegions::compute(card);
        let p = shell.handle_pointer_press_masked(
            reg.thumb.x + 20.0,
            reg.thumb.y + 20.0,
            false,
            &mut theme,
            false,
        );
        assert!(p.consumed);
        let click = shell
            .handle_pointer_release(&mut theme)
            .expect("short click release should launch editor");
        assert_eq!(
            click.launch_args,
            Some((
                "rage-screenshot".into(),
                vec!["--edit".into(), shot_path.to_string_lossy().into_owned()],
            ))
        );

        // Dragging >= 6px from thumbnail triggers compositor Wayland DnD request & floating ghost.
        shell.show_screenshot_preview(shot_path.clone(), true);
        assert!(shell
            .handle_pointer_press_masked(reg.thumb.x + 20.0, reg.thumb.y + 20.0, false, &mut theme, false)
            .consumed);
        assert!(shell.handle_pointer_motion(reg.thumb.x + 48.0, reg.thumb.y + 24.0, &theme, false));
        let dnd_req = shell
            .take_pending_screenshot_dnd()
            .expect("drag past threshold should emit DnD start request");
        assert_eq!(dnd_req.path, shot_path);
        assert!(shell.is_screenshot_dnd_active());
        assert_eq!(
            shell.effective_cursor_shape(&theme, &CursorImageStatus::default_named(), false),
            Some(CursorShape::Grabbing)
        );
        shell.set_screenshot_dnd_accepted(true);
        shell.finish_screenshot_preview_drag(true);
        assert!(!shell.is_screenshot_dnd_active());
    }

    #[test]
    fn screenshot_remember_last_region_restores_across_sessions() {
        let mut theme = RageTheme::default();
        let mut shell = ShellState::new(&theme);
        shell.begin_screenshot_interactive("s1.png".into(), false, false);
        assert!(shell.handle_pointer_press_masked(100.0, 120.0, false, &mut theme, false).consumed);
        assert!(shell.handle_pointer_motion(360.0, 320.0, &theme, false));
        shell.handle_pointer_release(&mut theme);
        assert!(shell.handle_overlay_key(keysyms::KEY_Return.into(), None));
        let first = shell.take_completed_screenshot().expect("first shot");
        assert_eq!(first.crop, Some(Rect::new(100.0, 120.0, 260.0, 200.0)));

        shell.begin_screenshot_interactive("s2.png".into(), false, false);
        assert_eq!(
            shell.screenshot_select.as_ref().and_then(|s| s.locked_rect),
            Some(Rect::new(100.0, 120.0, 260.0, 200.0))
        );
    }

    #[test]
    fn screenshot_select_escape_and_right_click_cancel_cleanly() {
        let mut theme = RageTheme::default();
        let mut shell = ShellState::new(&theme);
        shell.begin_screenshot_select(
            ScreenshotSelectMode::Region,
            "/tmp/cancel.png".into(),
            true,
        );
        assert!(shell.handle_overlay_key(keysyms::KEY_Escape.into(), None));
        assert_eq!(shell.overlay, ActiveOverlay::None);
        assert!(shell.take_screenshot_cancelled());
        assert!(shell.take_completed_screenshot().is_none());

        shell.begin_screenshot_select(
            ScreenshotSelectMode::Window,
            "/tmp/cancel2.png".into(),
            true,
        );
        let rc = shell.handle_pointer_press_masked(300.0, 300.0, true, &mut theme, false);
        assert!(rc.consumed);
        assert_eq!(shell.overlay, ActiveOverlay::None);
        assert!(shell.take_screenshot_cancelled());
    }

    #[test]
    fn sync_dock_running_apps_skips_rebuild_when_unchanged() {
        let theme = RageTheme::default();
        let mut shell = ShellState::new(&theme);
        let running = vec!["org.rageos.Terminal".to_string()];
        assert!(shell.sync_dock_running_apps(&theme, &running));
        shell.ui_dirty = false;
        shell.dock_dirty = false;
        shell.topbar_dirty = false;

        // Calling again with identical running app IDs must not rebuild or dirty any buffer
        assert!(!shell.sync_dock_running_apps(&theme, &running));
        assert!(!shell.ui_dirty);
        assert!(!shell.dock_dirty);
        assert!(!shell.topbar_dirty);

        // Changing focused app name updates only TopBar, not ui_dirty
        assert!(shell.set_focused_app_info("Terminal", Some("org.rageos.Terminal")));
        assert!(shell.topbar_dirty);
        assert!(!shell.ui_dirty);
    }

    #[test]
    fn resolves_application_name_from_app_id_and_desktop_entry_instead_of_tab_title() {
        let chrome_entry = DesktopEntry {
            id: "google-chrome".into(),
            name: "Google Chrome".into(),
            comment: "Web Browser".into(),
            exec: "/usr/bin/google-chrome-stable %U".into(),
            icon: Some("google-chrome".into()),
            startup_wm_class: Some("Google-chrome".into()),
            categories: vec!["Network".into(), "WebBrowser".into()],
            mime_types: vec![],
            terminal: false,
            desktop_path: PathBuf::from("/usr/share/applications/google-chrome.desktop"),
        };
        let apps = vec![chrome_entry];
        let long_tab = "Задачи #5444841: ОТП GSM установка - WORK.BINOTEL.COM - Google Chrome";

        assert_eq!(
            resolve_focused_app_name(long_tab, Some("google-chrome"), &apps),
            "Google Chrome"
        );
        assert_eq!(
            resolve_focused_app_name(long_tab, Some("Google-chrome"), &apps),
            "Google Chrome"
        );
        assert_eq!(
            resolve_focused_app_name(long_tab, Some("google-chrome"), &[]),
            "Google Chrome"
        );
        assert_eq!(
            resolve_focused_app_name("Some Page - Mozilla Firefox", None, &apps),
            "Mozilla Firefox"
        );
        assert_eq!(
            resolve_focused_app_name("Discover", Some("org.rageos.Store"), &apps),
            "App Store"
        );
    }

    #[test]
    fn topbar_battery_and_wifi_clicks_open_dedicated_popups_instead_of_control_center() {
        let mut theme = RageTheme::default();
        let mut shell = ShellState::new(&theme);
        shell.model.show_battery = true;
        shell.model.show_wifi = true;
        let top_reg = TopBarRegions::compute(&shell.layout, &mut shell.fonts, &shell.model);

        let batt_click = shell.handle_pointer_press(
            top_reg.batt_icon.x + top_reg.batt_icon.w * 0.5,
            14.0,
            false,
            &mut theme,
        );
        assert!(batt_click.consumed);
        assert_eq!(shell.overlay, ActiveOverlay::None);
        assert_eq!(shell.open_menu.as_ref().map(|m| m.tag.as_str()), Some("battery"));

        let batt_close = shell.handle_pointer_press(
            top_reg.batt_icon.x + top_reg.batt_icon.w * 0.5,
            14.0,
            false,
            &mut theme,
        );
        assert!(batt_close.consumed);
        assert!(shell.open_menu.is_none());

        let wifi_click = shell.handle_pointer_press(
            top_reg.wifi_icon.x + top_reg.wifi_icon.w * 0.5,
            14.0,
            false,
            &mut theme,
        );
        assert!(wifi_click.consumed);
        assert_eq!(shell.overlay, ActiveOverlay::None);
        assert_eq!(shell.open_menu.as_ref().map(|m| m.tag.as_str()), Some("wifi"));
    }

    #[test]
    fn launcher_and_lock_pointer_motion_only_dirties_overlay_when_target_changes() {
        let theme = RageTheme::default();
        let mut shell = ShellState::new(&theme);
        shell.overlay = ActiveOverlay::Launcher;
        shell.apps = vec![
            DesktopEntry {
                id: "org.rageos.Files".into(),
                name: "Files".into(),
                comment: String::new(),
                exec: "rage-files".into(),
                icon: None,
                startup_wm_class: None,
                categories: vec![],
                mime_types: vec![],
                terminal: false,
                desktop_path: PathBuf::from("/usr/share/applications/org.rageos.Files.desktop"),
            },
            DesktopEntry {
                id: "org.rageos.Terminal".into(),
                name: "Terminal".into(),
                comment: String::new(),
                exec: "rage-terminal".into(),
                icon: None,
                startup_wm_class: None,
                categories: vec![],
                mime_types: vec![],
                terminal: false,
                desktop_path: PathBuf::from("/usr/share/applications/org.rageos.Terminal.desktop"),
            },
        ];
        shell.launcher_item_count = 2;
        shell.ui_dirty = false;
        shell.overlay_dirty = false;
        shell.dock_dirty = false;
        shell.topbar_dirty = false;

        let m = LauncherGridMetrics::compute(
            shell.layout.launcher.size.w as f32,
            shell.layout.launcher.size.h as f32,
        );
        let c0x = m.start_x + 20.0;
        let c0y = m.start_y + 20.0;

        // First move onto cell 0 marks overlay_dirty, never dock_dirty
        shell.handle_pointer_motion(c0x, c0y, &theme, false);
        assert!(shell.overlay_dirty);
        assert!(!shell.dock_dirty);
        shell.overlay_dirty = false;

        // Moving inside the same cell must NOT trigger redraws
        shell.handle_pointer_motion(c0x + 8.0, c0y + 8.0, &theme, false);
        assert!(!shell.overlay_dirty);
        assert!(!shell.dock_dirty);

        // Moving to cell 1 marks overlay_dirty once
        shell.handle_pointer_motion(m.start_x + m.cell_w + m.gap + 20.0, c0y, &theme, false);
        assert!(shell.overlay_dirty);
        shell.overlay_dirty = false;

        // LockScreen empty-space motion never dirties topbar/dock/overlay
        shell.overlay = ActiveOverlay::LockScreen;
        shell.handle_pointer_motion(200.0, 300.0, &theme, false);
        assert!(!shell.overlay_dirty);
        assert!(!shell.topbar_dirty);
        assert!(!shell.dock_dirty);

        // Moving onto LockScreen layout pill dirties overlay once
        let lp = rage_ui::AuthHitRegions::layout_pill_rect(shell.output_size.w as f32);
        shell.handle_pointer_motion(lp.x + 8.0, lp.y + 8.0, &theme, false);
        assert!(shell.overlay_dirty);
        shell.overlay_dirty = false;
        shell.handle_pointer_motion(lp.x + 12.0, lp.y + 10.0, &theme, false);
        assert!(!shell.overlay_dirty);
    }

    #[test]
    fn clipboard_history_overview_hover_and_snap_preview_behave_cleanly() {
        let theme = RageTheme::default();
        let mut shell = ShellState::new(&theme);

        // Clipboard deduplication and cap at 20
        for i in 0..24 {
            shell.push_clipboard_entry(format!("item {i}"));
        }
        assert_eq!(shell.clipboard_entries.len(), 20);
        assert_eq!(shell.clipboard_entries[0].text, "item 23");
        shell.push_clipboard_entry("item 10".into());
        assert_eq!(shell.clipboard_entries.len(), 20);
        assert_eq!(shell.clipboard_entries[0].text, "item 10");

        // Drag-to-snap preview toggles backdrop_dirty only on change
        shell.backdrop_dirty = false;
        let preview = Some((
            crate::handlers::WindowSnap::Left,
            Rect::new(8.0, 36.0, 628.0, 756.0),
        ));
        shell.set_snap_preview(preview);
        assert!(shell.backdrop_dirty);
        shell.backdrop_dirty = false;
        shell.set_snap_preview(preview);
        assert!(!shell.backdrop_dirty);
        shell.set_snap_preview(None);
        assert!(shell.backdrop_dirty);

        // Overview & WindowSwitcher hover dirtying only on transition
        shell.open_overview(
            0,
            [1, 0, 0, 0],
            vec![OverviewCard {
                window_key: 42,
                title: "Notes".into(),
                app_name: "Editor".into(),
                app_id: Some("org.rageos.Editor".into()),
                icon: None,
                minimized: false,
            }],
        );
        shell.overlay_dirty = false;
        shell.handle_pointer_motion(10.0, 400.0, &theme, false);
        assert!(!shell.overlay_dirty);
        let ov = OverviewLayout::compute(
            shell.output_size.w as f32,
            shell.output_size.h as f32,
            4,
            1,
        );
        let p1 = ov.workspace_pills[1];
        shell.handle_pointer_motion(p1.x + 10.0, p1.y + 10.0, &theme, false);
        assert!(shell.overlay_dirty);
        shell.overlay_dirty = false;
        shell.handle_pointer_motion(p1.x + 14.0, p1.y + 12.0, &theme, false);
        assert!(!shell.overlay_dirty);
    }

    #[test]
    fn non_overlapping_work_area_commits_skip_eager_backdrop_invalidation() {
        let theme = RageTheme::default();
        let mut shell = ShellState::new(&theme);
        shell.ui_dirty = false;
        shell.topbar_dirty = false;
        shell.dock_dirty = false;
        shell.popup_dirty = false;
        shell.overlay_dirty = false;
        shell.toasts_dirty = false;
        shell.osd_dirty = false;
        shell.backdrop_dirty = false;
        shell.backdrop_content_dirty = false;
        shell.backdrop_stale = false;
        shell.backdrop_overlay_active = false;

        // Window strictly inside center work_area does not touch TopBar or Dock
        let work_rect = Rectangle::new((60, shell.layout.topbar.size.h + 10).into(), (600, 400).into());
        assert!(!shell.rect_overlaps_frosted_panels(work_rect, false));
        shell.mark_backdrop_stale();
        assert!(!shell.backdrop_dirty);
        assert!(!shell.needs_redraw());

        // Window overlapping Dock IS detected, unless fullscreen panels are hidden
        let dock_rect = shell.layout.dock;
        assert!(shell.rect_overlaps_frosted_panels(dock_rect, false));
        assert!(!shell.rect_overlaps_frosted_panels(dock_rect, true));

        // Opening an overlay promotes stale backdrop cleanly
        shell.overlay = ActiveOverlay::ControlCenter;
        assert!(shell.backdrop_promotion_needed());
        assert!(shell.needs_redraw());
    }

    #[test]
    fn medium_deep_tiers_invalidate_on_stale_and_trigger_redraw_on_popup() {
        let theme = RageTheme::default();
        let mut shell = ShellState::new(&theme);
        shell.ui_dirty = false;
        shell.topbar_dirty = false;
        shell.dock_dirty = false;
        shell.popup_dirty = false;
        shell.overlay_dirty = false;
        shell.toasts_dirty = false;
        shell.osd_dirty = false;
        shell.backdrop_dirty = false;
        shell.backdrop_content_dirty = false;
        shell.backdrop_stale = false;
        shell.backdrop_overlay_active = false;
        shell.backdrop_tiers_valid = true;

        // Mark backdrop stale when no popup/overlay is visible: tiers invalidate without eager redraw
        shell.mark_backdrop_stale();
        assert!(!shell.backdrop_tiers_valid);
        assert!(!shell.needs_redraw());

        // Even if backdrop_stale was cleared by a Clear/Crisp-only update, missing medium/deep tiers
        // still trigger redraw when a popup toast or overlay opens.
        shell.backdrop_stale = false;
        shell.toasts.push(ActiveToast {
            id: 1,
            app_name: "Test".into(),
            app_icon: String::new(),
            desktop_entry: String::new(),
            image_path: String::new(),
            thumbnail: None,
            summary: "Title".into(),
            body: "Body".into(),
            body_lines: vec!["Body".into()],
            card_h: 76.0,
            actions: Vec::new(),
            default_action: None,
            urgency: 1,
            expire_ms: 5000,
            transient: false,
            resident: false,
            progress: None,
            category: String::new(),
            time_label: "now".into(),
            hovered: false,
            elapsed_ms: 0.0,
            anim_x: 0.0,
            anim_y: 42.0,
            exiting: false,
            last_timer_bucket: 0,
            last_tick: Instant::now(),
            created_at: Instant::now(),
        });
        assert!(shell.needs_medium_deep_tiers());
        assert!(shell.needs_redraw());

        shell.toasts.clear();
        shell.overlay = ActiveOverlay::ControlCenter;
        assert!(shell.needs_medium_deep_tiers());
        assert!(shell.needs_redraw());
    }

    #[test]
    fn right_topbar_battery_pct_ethernet_dnd_and_overflow_behave_cleanly() {
        let mut theme = RageTheme::default();
        let mut shell = ShellState::new(&theme);

        let reg_compact = TopBarRegions::compute(&shell.layout, &mut shell.fonts, &shell.model);
        assert!(!shell.model.show_battery_pct);
        assert_eq!(reg_compact.dnd_icon.w, 0.0);

        // Enabling DND exposes Focus icon; toggling Battery % widens pill hitbox without moving left menus
        shell.model.dnd_enabled = true;
        shell.model.show_battery_pct = true;
        shell.model.battery_pct = 42;
        let reg_pct = TopBarRegions::compute(&shell.layout, &mut shell.fonts, &shell.model);
        assert!(reg_pct.batt_icon.w > reg_compact.batt_icon.w + 15.0);
        assert!(reg_pct.dnd_icon.w > 0.0);
        assert_eq!(reg_pct.menus, reg_compact.menus);
        assert_eq!(reg_pct.app_btn, reg_compact.app_btn);
        assert_eq!(reg_pct.user_btn, reg_compact.user_btn);

        // Wired Ethernet keeps network slot visible even when Wi-Fi indicator toggle is disabled
        shell.model.show_wifi = false;
        shell.model.ethernet_connected = true;
        let reg_eth = TopBarRegions::compute(&shell.layout, &mut shell.fonts, &shell.model);
        assert!(reg_eth.wifi_icon.w > 0.0);

        // Overflow chevron collapses tray items beyond 4 and expands cleanly on click
        let tray: Vec<TrayItem> = (0..6)
            .map(|i| TrayItem {
                service: format!("org.test.Tray{i}"),
                bus_name: format!(":1.{i}"),
                object_path: "/StatusNotifierItem".into(),
                id: format!("app-{i}"),
                title: format!("App {i}"),
                icon_pixmap: None,
                menu_path: None,
                item_is_menu: false,
            })
            .collect();
        shell.set_tray_items(tray);
        let reg_ov = TopBarRegions::compute(&shell.layout, &mut shell.fonts, &shell.model);
        assert_eq!(reg_ov.tray_items.len(), 4);
        assert_eq!(reg_ov.hidden_tray_indices, vec![4, 5]);
        assert!(reg_ov.overflow_btn.w > 0.0);

        let click_ov = shell.handle_pointer_press(
            reg_ov.overflow_btn.x + reg_ov.overflow_btn.w * 0.5,
            reg_ov.overflow_btn.y + 8.0,
            false,
            &mut theme,
        );
        assert!(click_ov.consumed);
        assert!(shell.model.tray_overflow_expanded);

        // ToggleBatteryPct popup action syncs model and theme preference
        let pct_res = shell.execute_popup_action(PopupAction::ToggleBatteryPct, &mut theme);
        assert!(pct_res.consumed);
        assert_eq!(pct_res.show_battery_pct_changed, Some(false));
        assert!(!shell.model.show_battery_pct);
        assert!(!theme.prefs.show_battery_pct);

        // Exercise TopBar rasterizer and verify monochrome AC-full cutout bolt vs low-battery red
        shell.model.show_battery_pct = true;
        shell.model.top_light_fg = true;
        shell.model.battery_pct = 100;
        shell.model.battery_charging = false;
        shell.model.battery_ac_online = true;
        shell.model.power_profile = "balanced".into();
        let (ac_px, reg_ac) = crate::shell_ui::rasterize_topbar_pixels(
            &shell.layout,
            &theme,
            &mut shell.fonts,
            &shell.model,
            ActiveOverlay::None,
            None,
            None,
            0.0,
            0.0,
        );
        let top_w = shell.layout.topbar.size.w;
        let rx0 = (reg_ac.batt_icon.x.floor() as i32).max(0);
        let rx1 = ((reg_ac.batt_icon.x + reg_ac.batt_icon.w).ceil() as i32).min(top_w);
        let mut has_green_cast = false;
        for py in 0..shell.layout.topbar.size.h {
            for px in rx0..rx1 {
                let i = ((py * top_w + px) * 4) as usize;
                let (b, g, r, a) = (ac_px[i], ac_px[i + 1], ac_px[i + 2], ac_px[i + 3]);
                if a > 20 && g > r.saturating_add(20) && g > b.saturating_add(20) {
                    has_green_cast = true;
                }
            }
        }
        assert!(!has_green_cast, "AC/full battery capsule must remain monochrome without green tint");

        shell.model.battery_ac_online = false;
        shell.model.battery_pct = 15;
        let (low_px, reg_low) = crate::shell_ui::rasterize_topbar_pixels(
            &shell.layout,
            &theme,
            &mut shell.fonts,
            &shell.model,
            ActiveOverlay::None,
            None,
            None,
            0.0,
            0.0,
        );
        let lx0 = (reg_low.batt_icon.x.floor() as i32).max(0);
        let lx1 = ((reg_low.batt_icon.x + reg_low.batt_icon.w).ceil() as i32).min(top_w);
        let mut has_red = false;
        for py in 0..shell.layout.topbar.size.h {
            for px in lx0..lx1 {
                let i = ((py * top_w + px) * 4) as usize;
                let (b, g, r, a) = (low_px[i], low_px[i + 1], low_px[i + 2], low_px[i + 3]);
                if a > 80 && r > g.saturating_add(80) && r > b.saturating_add(80) {
                    has_red = true;
                }
            }
        }
        assert!(has_red, "discharging <=20% battery should highlight in red");
    }

    #[test]
    fn wireless_signal_tiers_and_proc_parser_behave_accurately() {
        let sample = "Inter-| sta-|   Quality        |   Discarded packets\n face | tus | link  level  noise |  nwid\n wlan0: 0000   56.  -54.  -256        0\n";
        let pct = rage_sys::system_info::parse_proc_net_wireless(sample);
        assert_eq!(pct, 80);
        assert_eq!(IconKind::wifi_for_signal(true, true, 80), IconKind::Wifi);
        assert_eq!(IconKind::wifi_for_signal(true, true, 50), IconKind::WifiGood);
        assert_eq!(IconKind::wifi_for_signal(true, true, 20), IconKind::WifiWeak);
        assert_eq!(IconKind::wifi_for_signal(false, false, 0), IconKind::WifiOffline);
    }

    #[test]
    fn popup_menu_disabled_items_and_reduce_transparency_sync_cleanly() {
        let mut theme = RageTheme::default();
        theme.prefs.reduce_transparency = true;
        let mut shell = ShellState::new(&theme);
        assert!(shell.model.reduce_transparency);

        let items = vec![
            PopupMenuItem::header("Actions"),
            PopupMenuItem::item("Open", PopupAction::ToggleLauncher).with_icon(IconKind::Launcher),
            PopupMenuItem::disabled("Unavailable").with_icon(IconKind::Clear),
            PopupMenuItem::separator(),
            PopupMenuItem::destructive("Delete", PopupAction::EmptyTrash),
        ];
        let menu = PopupMenu::new("ctx_test", 100.0, 100.0, 200.0, shell.output_size, items);
        // Header (row 0) and disabled item (row 2) must not dispatch click targets
        assert_eq!(menu.item_index_at(140.0, 106.0 + 10.0), None);
        assert_eq!(menu.item_index_at(140.0, 106.0 + 26.0 + 10.0), Some(1));
        assert_eq!(menu.item_index_at(140.0, 106.0 + 26.0 + 34.0 + 10.0), None);
        let _buf = render_popup_menu_buffer(&menu, &shell.ui, &theme, &mut shell.fonts, 140.0, 106.0 + 36.0);
    }

    #[test]
    fn topbar_keyboard_indicator_keycap_and_popup_menu() {
        let mut theme = RageTheme::default();
        let mut shell = ShellState::new(&theme);
        let reg_compact = TopBarRegions::compute(&shell.layout, &mut shell.fonts, &shell.model);
        assert!(!shell.model.show_input_name);
        assert!(reg_compact.kbd_btn.w >= 28.0);

        // Left-click opens dedicated "kbd" popup menu instead of cycling directly
        let open = shell.handle_pointer_press(
            reg_compact.kbd_btn.x + reg_compact.kbd_btn.w * 0.5,
            reg_compact.kbd_btn.y + 8.0,
            false,
            &mut theme,
        );
        assert!(open.consumed);
        assert!(!open.switch_keyboard_layout);
        assert_eq!(shell.open_menu.as_ref().map(|m| m.tag.as_str()), Some("kbd"));

        // Selecting layout index emits explicit layout change
        let pick_ru = shell.execute_popup_action(PopupAction::SetKeyboardLayout(1), &mut theme);
        assert!(pick_ru.consumed);
        assert_eq!(pick_ru.set_keyboard_layout_index, Some(1));

        // Toggling Show Input Source Name widens indicator hitbox and syncs theme pref
        let toggle_name = shell.execute_popup_action(PopupAction::ToggleShowInputName, &mut theme);
        assert!(toggle_name.consumed);
        assert_eq!(toggle_name.show_input_name_changed, Some(true));
        assert!(shell.model.show_input_name);
        assert!(theme.prefs.show_input_name);
        let reg_named = TopBarRegions::compute(&shell.layout, &mut shell.fonts, &shell.model);
        assert!(reg_named.kbd_btn.w > reg_compact.kbd_btn.w + 14.0);

        // Right-click on kbd_btn cycles layout immediately
        let rclick = shell.handle_pointer_press(
            reg_named.kbd_btn.x + 8.0,
            reg_named.kbd_btn.y + 8.0,
            true,
            &mut theme,
        );
        assert!(rclick.consumed);
        assert!(rclick.switch_keyboard_layout);

        let _px = crate::shell_ui::rasterize_topbar_pixels(
            &shell.layout,
            &theme,
            &mut shell.fonts,
            &shell.model,
            ActiveOverlay::None,
            shell.open_menu.as_ref(),
            None,
            reg_named.kbd_btn.x + 10.0,
            reg_named.kbd_btn.y + 8.0,
        );
    }

    #[test]
    fn topbar_right_cluster_order_and_live_toggle_popovers() {
        let mut theme = RageTheme::default();
        let mut shell = ShellState::new(&theme);
        shell.model.show_battery = true;
        shell.model.show_wifi = true;
        shell.model.show_search = true;

        let reg = TopBarRegions::compute(&shell.layout, &mut shell.fonts, &shell.model);
        assert!(reg.batt_icon.x < reg.wifi_icon.x);
        assert!(reg.wifi_icon.x < reg.kbd_btn.x);
        assert!(reg.kbd_btn.x < reg.search_icon.x);
        assert!(reg.search_icon.x < reg.cc_icon.x);
        assert!(reg.cc_icon.x < reg.clock_btn.x);

        // Open Wi-Fi popover and click its native toggle row without closing the popover
        let open_wifi = shell.handle_pointer_press(
            reg.wifi_icon.x + reg.wifi_icon.w * 0.5,
            14.0,
            false,
            &mut theme,
        );
        assert!(open_wifi.consumed);
        let menu = shell.open_menu.as_ref().expect("wifi menu");
        assert_eq!(menu.items[0].toggle_state, Some(true));
        let toggle_res = shell.handle_pointer_press(
            menu.rect.x + menu.rect.w - 20.0,
            menu.rect.y + 18.0,
            false,
            &mut theme,
        );
        assert!(toggle_res.consumed);
        assert!(shell.ui.active_switch.is_some(), "pressing switch pill should start drag/lift");
        assert!(shell.model.wifi_enabled, "wifi should remain until pointer release");
        shell.handle_pointer_release(&mut theme);
        assert!(!shell.model.wifi_enabled);
        let updated_menu = shell.open_menu.as_ref().expect("toggle keeps wifi popover open");
        assert_eq!(updated_menu.items[0].toggle_state, Some(false));

        // Open Battery popover and click its Show Percentage toggle row
        let open_batt = shell.handle_pointer_press(
            reg.batt_icon.x + reg.batt_icon.w * 0.5,
            14.0,
            false,
            &mut theme,
        );
        assert!(open_batt.consumed);
        let batt_menu = shell.open_menu.as_ref().expect("battery menu");
        let pct_idx = batt_menu
            .items
            .iter()
            .position(|i| i.action == PopupAction::ToggleBatteryPct)
            .expect("battery percentage toggle row");
        assert_eq!(batt_menu.items[pct_idx].toggle_state, Some(false));
        let y_off: f32 = 6.0 + batt_menu.items[..pct_idx].iter().map(popup_item_height).sum::<f32>() + 16.0;
        let click_pct = shell.handle_pointer_press(
            batt_menu.rect.x + 40.0,
            batt_menu.rect.y + y_off,
            false,
            &mut theme,
        );
        assert!(click_pct.consumed);
        assert!(shell.model.show_battery_pct);
        assert_eq!(
            shell.open_menu.as_ref().unwrap().items[pct_idx].toggle_state,
            Some(true)
        );
    }

    #[test]
    fn power_and_logout_menu_items_require_confirmation_dialog() {
        let mut theme = RageTheme::default();
        let mut shell = ShellState::new(&theme);

        // Restart popup action opens ConfirmDialog instead of immediate reboot
        let res = shell.execute_popup_action(PopupAction::Restart, &mut theme);
        assert!(res.consumed);
        assert!(res.power_action.is_none());
        assert_eq!(shell.overlay, ActiveOverlay::ConfirmDialog);
        assert_eq!(
            shell.confirm_dialog.as_ref().map(|d| d.kind),
            Some(ConfirmDialogKind::Restart)
        );

        // Cancel button aborts without emitting PowerAction
        let cl = ConfirmDialogLayout::compute(1280.0, 800.0);
        let cancel = shell.handle_pointer_press(
            cl.cancel_btn.x + 10.0,
            cl.cancel_btn.y + 10.0,
            false,
            &mut theme,
        );
        assert!(cancel.consumed);
        assert!(cancel.power_action.is_none());
        assert_eq!(shell.overlay, ActiveOverlay::None);

        // Shut Down opens destructive ConfirmDialog and clicking confirm returns PowerOff
        let res_off = shell.execute_popup_action(PopupAction::PowerOff, &mut theme);
        assert!(res_off.power_action.is_none());
        assert_eq!(shell.overlay, ActiveOverlay::ConfirmDialog);
        assert!(shell.confirm_dialog.as_ref().unwrap().is_destructive());
        let confirm = shell.handle_pointer_press(
            cl.confirm_btn.x + 10.0,
            cl.confirm_btn.y + 10.0,
            false,
            &mut theme,
        );
        assert_eq!(confirm.power_action, Some(PowerAction::PowerOff));
        assert_eq!(shell.overlay, ActiveOverlay::None);

        // Log Out confirms via Return key and Escape dismisses
        let res_lo = shell.execute_popup_action(PopupAction::Logout, &mut theme);
        assert!(!res_lo.logout);
        assert_eq!(shell.overlay, ActiveOverlay::ConfirmDialog);
        assert!(shell.handle_overlay_key(keysyms::KEY_Return.into(), Some('\r')));
        assert!(shell.take_confirmed_logout());
        assert_eq!(shell.overlay, ActiveOverlay::None);

        shell.open_confirm_dialog(ConfirmDialogKind::Restart);
        assert!(shell.handle_overlay_key(keysyms::KEY_Escape.into(), None));
        assert!(shell.take_confirmed_power_action().is_none());
        assert_eq!(shell.overlay, ActiveOverlay::None);
    }

    #[test]
    fn wifi_connect_opens_password_modal_for_unsaved_secured_network() {
        let mut theme = RageTheme::default();
        let mut shell = ShellState::new(&theme);
        shell.model.wifi_networks = vec![
            WifiNetworkEntry {
                active: false,
                ssid: "Home_5G".into(),
                signal: 88,
                security: "WPA2".into(),
                saved: false,
            },
            WifiNetworkEntry {
                active: false,
                ssid: "Cafe_Free".into(),
                signal: 72,
                security: "--".into(),
                saved: false,
            },
        ];

        // Open network does not open password modal
        shell.execute_popup_action(PopupAction::ConnectWifi("Cafe_Free".into()), &mut theme);
        assert_eq!(shell.overlay, ActiveOverlay::None);

        // Unsaved WPA2 network opens WifiPassword modal
        shell.execute_popup_action(PopupAction::ConnectWifi("Home_5G".into()), &mut theme);
        assert_eq!(shell.overlay, ActiveOverlay::WifiPassword);
        assert_eq!(
            shell.wifi_password.as_ref().map(|w| w.ssid.as_str()),
            Some("Home_5G")
        );

        // Toggle show_password by label, and verify switch press-hold lifts without immediate flip until release
        let wl = WifiModalLayout::compute(1280.0, 800.0);
        shell.handle_pointer_press(wl.toggle_row.x + 12.0, wl.toggle_row.y + 8.0, false, &mut theme);
        assert!(shell.wifi_password.as_ref().unwrap().show_password);
        shell.handle_pointer_press(
            wl.toggle_switch.x + wl.toggle_switch.w * 0.5,
            wl.toggle_switch.y + wl.toggle_switch.h * 0.5,
            false,
            &mut theme,
        );
        assert!(shell.ui.active_switch.is_some());
        assert!(shell.wifi_password.as_ref().unwrap().show_password);
        shell.handle_pointer_release(&mut theme);
        assert!(!shell.wifi_password.as_ref().unwrap().show_password);
        shell.handle_pointer_press(wl.toggle_row.x + 12.0, wl.toggle_row.y + 8.0, false, &mut theme);
        assert!(shell.wifi_password.as_ref().unwrap().show_password);
        shell.handle_overlay_key(keysyms::KEY_a.into(), Some('s'));
        shell.handle_overlay_key(keysyms::KEY_b.into(), Some('e'));
        shell.handle_overlay_key(keysyms::KEY_c.into(), Some('c'));
        shell.handle_overlay_key(keysyms::KEY_Return.into(), Some('\r'));
        assert_eq!(shell.wifi_password.as_ref().unwrap().password, "sec");
        assert!(shell.wifi_password.as_ref().unwrap().connecting);

        // Close via Close button when not connecting
        shell.wifi_password.as_mut().unwrap().connecting = false;
        shell.handle_pointer_press(wl.close_btn.x + 12.0, wl.close_btn.y + 12.0, false, &mut theme);
        assert_eq!(shell.overlay, ActiveOverlay::None);
        assert!(shell.wifi_password.is_none());
    }

    #[test]
    fn parse_nmcli_wifi_list_handles_colons_security_and_saved_profiles() {
        let raw = "yes:90:WPA2:Home\\:Net\nno:65:WPA2 WPA3:Office_5G\nno:40:--:Cafe_Free\n";
        let mut saved = std::collections::HashSet::new();
        saved.insert("Home:Net".to_string());
        let nets = parse_nmcli_wifi_list(raw, &saved);
        assert_eq!(nets.len(), 3);
        assert_eq!(nets[0].ssid, "Home:Net");
        assert!(nets[0].active);
        assert!(nets[0].saved);
        assert!(nets[0].is_secured());
        assert_eq!(nets[1].ssid, "Office_5G");
        assert!(!nets[1].saved);
        assert!(nets[1].is_secured());
        assert_eq!(nets[2].ssid, "Cafe_Free");
        assert!(!nets[2].is_secured());
    }

    #[test]
    fn power_splash_suppresses_input_and_renders_fullscreen() {
        let mut theme = RageTheme::default();
        let mut shell = ShellState::new(&theme);
        shell.show_power_splash("Shutting down...");
        assert_eq!(shell.overlay, ActiveOverlay::PowerSplash);
        assert!(shell.handle_overlay_key(keysyms::KEY_Escape.into(), None));
        assert_eq!(shell.overlay, ActiveOverlay::PowerSplash);
        let click = shell.handle_pointer_press(100.0, 100.0, false, &mut theme);
        assert!(click.consumed);
        assert_eq!(shell.overlay, ActiveOverlay::PowerSplash);

        if let Ok(path) = std::env::var("RAGE_DUMP_POWERSPLASH_PNG") {
            let ps = shell.power_splash.as_ref().unwrap();
            let mut pixels =
                render_power_splash_pixels(1280, 800, ps, Instant::now(), &mut shell.fonts);
            for px in pixels.as_chunks_mut::<4>().0 {
                px.swap(0, 2);
            }
            let _ = rage_ui::save_rgba_png(std::path::Path::new(&path), 1280, 800, &pixels, false);
        }
    }

    #[test]
    fn analyzes_topbar_and_dock_contrast_from_wallpaper_regions() {
        let mk_img = |w: i32, h: i32, fill_fn: &dyn Fn(i32, i32) -> [u8; 3]| -> PremulImage {
            let mut data = Vec::with_capacity((w * h * 4) as usize);
            for y in 0..h {
                for x in 0..w {
                    let rgb = fill_fn(x, y);
                    data.extend_from_slice(&[rgb[2], rgb[1], rgb[0], 255]);
                }
            }
            PremulImage { width: w, height: h, data }
        };

        // 1. Dark smooth top & dark bottom -> white fg for both topbar & floating light dock
        let dark_smooth = mk_img(100, 100, &|_, _| [20, 40, 70]);
        assert_eq!(analyze_wallpaper_top_strip(&dark_smooth, 32), (true, true));
        assert!(analyze_wallpaper_dock_strip(&dark_smooth, 68, false, true, false));
        assert!(!analyze_wallpaper_dock_strip(&dark_smooth, 68, false, false, false));
        assert!(!analyze_wallpaper_dock_strip(&dark_smooth, 68, false, true, true));

        // 2. Bright center + dark corners in top strip -> left/right corner sampling picks white fg
        let split_top = mk_img(100, 100, &|x, _| {
            if (38..62).contains(&x) {
                [255, 220, 120]
            } else {
                [25, 45, 75]
            }
        });
        assert_eq!(analyze_wallpaper_top_strip(&split_top, 32), (true, true));

        // 3. Uniformly bright smooth wallpaper -> dark ink for both topbar & dock
        let bright_smooth = mk_img(100, 100, &|_, _| [240, 244, 248]);
        assert_eq!(analyze_wallpaper_top_strip(&bright_smooth, 32), (false, true));
        assert!(!analyze_wallpaper_dock_strip(&bright_smooth, 68, false, true, false));
    }

    #[test]
    fn will_update_backdrop_and_gpu_dock_overlay_helpers_behave_cleanly() {
        let theme = RageTheme::default();
        let mut shell = ShellState::new(&theme);
        // Without blur textures generated yet, will_update_backdrop stays true.
        assert!(shell.will_update_backdrop());
        shell.sync_backdrop_tracking_flags();

        // Both full dock buffer and lightweight overlay buffer render with exact dimensions.
        let mut px_ov = Vec::new();
        let _ov = crate::shell_ui::render_dock_overlay_buffer_into(
            &shell.layout,
            &theme,
            &mut shell.fonts,
            &shell.dock_slots,
            0.0,
            0.0,
            Some(0),
            None,
            &[],
            0.0,
            true,
            &mut px_ov,
        );
        assert!(!px_ov.is_empty());

        // Ensure notification_center_rect_for safely handles stale indices without panicking.
        let mut expanded = std::collections::HashSet::new();
        expanded.insert("missing".into());
        let rect = shell.layout.notification_center_rect_for(false, &[], &expanded);
        assert!(rect.size.w > 0 && rect.size.h >= 142);
    }

    #[test]
    fn dock_context_menus_are_clean_context_aware_and_list_windows() {
        let mut theme = RageTheme::default();
        let mut shell = ShellState::new(&theme);
        shell.sync_dock_running_apps(&theme, &["rage-files".to_string()]);
        shell.set_dock_windows(vec![DockWindowEntry {
            key: 11,
            app_id: "rage-files".into(),
            title: "Home".into(),
            minimized: false,
            focused: true,
        }]);

        let slot = shell.dock_slots[1].clone();
        let cx = slot.rect.x + slot.rect.w * 0.5;
        let cy = slot.rect.y + slot.rect.h * 0.5;
        shell.handle_pointer_press(cx, cy, true, &mut theme);

        let menu = shell.open_menu.as_ref().expect("app context menu");
        let labels: Vec<&str> = menu.items.iter().map(|i| i.label.as_str()).collect();
        assert!(!labels.iter().any(|l| l.contains("Hiding") || l.contains("Magnification")));
        assert!(labels.contains(&"Hide"));
        assert!(!labels.contains(&"Show"));
        assert!(labels.contains(&"New Window"));
        assert!(labels.contains(&"Remove from Dock"));
        assert!(labels.contains(&"Quit"));
        shell.open_menu = None;

        // Multi-window switcher list in context menu
        shell.set_dock_windows(vec![
            DockWindowEntry {
                key: 11,
                app_id: "rage-files".into(),
                title: "Home".into(),
                minimized: false,
                focused: true,
            },
            DockWindowEntry {
                key: 22,
                app_id: "rage-files".into(),
                title: "Downloads".into(),
                minimized: false,
                focused: false,
            },
        ]);
        shell.handle_pointer_press(cx, cy, true, &mut theme);
        let menu = shell.open_menu.as_ref().expect("multi-window menu").clone();
        assert_eq!(menu.items[0].action, PopupAction::FocusWindow(11));
        assert!(menu.items[0].label.starts_with("✓ Home"));
        assert_eq!(menu.items[1].action, PopupAction::FocusWindow(22));
        assert_eq!(menu.items[1].label, "Downloads");

        // Click second window row to focus it
        let row2_x = menu.rect.x + 24.0;
        let row2_y = menu.rect.y + 6.0 + 34.0 + 16.0;
        let click_win = shell.handle_pointer_press(row2_x, row2_y, false, &mut theme);
        assert_eq!(click_win.focus_window_key, Some(22));

        // When all windows are minimized, show "Show" instead of "Hide"
        shell.set_dock_windows(vec![DockWindowEntry {
            key: 11,
            app_id: "rage-files".into(),
            title: "Home".into(),
            minimized: true,
            focused: false,
        }]);
        shell.handle_pointer_press(cx, cy, true, &mut theme);
        let menu = shell.open_menu.as_ref().expect("minimized menu");
        let labels: Vec<&str> = menu.items.iter().map(|i| i.label.as_str()).collect();
        assert!(labels.contains(&"Show"));
        assert!(!labels.contains(&"Hide"));
        shell.open_menu = None;

        // Dock divider / background opens dock:options with live toggles and Dock Settings tab
        let div = shell.dock_slots.iter().find(|s| s.is_divider).expect("dock divider").clone();
        shell.handle_pointer_press(div.rect.x + div.rect.w * 0.5, div.rect.y + div.rect.h * 0.5, true, &mut theme);
        let opts = shell.open_menu.as_ref().expect("dock:options menu").clone();
        assert_eq!(opts.tag, "dock:options");
        assert_eq!(opts.items[0].toggle_state, Some(shell.dock_auto_hide));
        assert_eq!(opts.items[1].toggle_state, Some(shell.dock_magnify));
        assert_eq!(
            opts.items[3].action,
            PopupAction::LaunchExec("rage-settings --tab dockdesktop".into())
        );

        let prev_hide = shell.dock_auto_hide;
        let toggle_res = shell.handle_pointer_press(opts.rect.x + 20.0, opts.rect.y + 20.0, false, &mut theme);
        assert_eq!(toggle_res.dock_auto_hide_changed, Some(!prev_hide));
        let rebuilt = shell.open_menu.as_ref().expect("toggle keeps dock:options open");
        assert_eq!(rebuilt.items[0].toggle_state, Some(!prev_hide));
    }

    #[test]
    fn dock_drag_reorders_and_drags_out_to_unpin_without_launching() {
        let mut theme = RageTheme::default();
        let mut shell = ShellState::new(&theme);
        assert_eq!(shell.pinned_apps[0], "rage-files");
        assert_eq!(shell.pinned_apps[1], "rage-store");

        let slot1 = shell.dock_slots[1].clone();
        let slot2 = shell.dock_slots[2].clone();
        let start_x = slot1.rect.x + slot1.rect.w * 0.5;
        let start_y = slot1.rect.y + slot1.rect.h * 0.5;
        let target_x = slot2.rect.x + slot2.rect.w * 0.5;

        let press = shell.handle_pointer_press(start_x, start_y, false, &mut theme);
        assert!(press.consumed && press.launch_exec.is_none());
        shell.handle_pointer_motion(target_x, start_y, &theme, false);
        assert_eq!(shell.pinned_apps[0], "rage-store");
        assert_eq!(shell.pinned_apps[1], "rage-files");
        assert!(shell.handle_pointer_release(&mut theme).is_none());
        assert_eq!(shell.pinned_apps[0], "rage-store");

        // Dragging well above the Dock unpins without launching
        let new_slot1 = shell.dock_slots[1].clone();
        let nx = new_slot1.rect.x + new_slot1.rect.w * 0.5;
        let ny = new_slot1.rect.y + new_slot1.rect.h * 0.5;
        shell.handle_pointer_press(nx, ny, false, &mut theme);
        shell.handle_pointer_motion(nx, shell.layout.dock.loc.y as f32 - 120.0, &theme, false);
        assert!(shell.dock_drag.as_ref().is_some_and(|d| d.active && d.will_unpin));
        assert!(shell.handle_pointer_release(&mut theme).is_none());
        assert!(!shell.is_app_pinned("rage-store"));
    }

    #[test]
    fn osd_layout_workspace_and_meter_sizes_and_animations() {
        let theme = RageTheme::default();
        let mut shell = ShellState::new(&theme);
        shell.refresh_ui_buffers(&theme);

        // Layout OSD anchored beneath TopBar layout pill
        shell.set_keyboard_layout("RU");
        let osd_layout = shell.osd.clone().expect("layout OSD active");
        assert_eq!(osd_layout.size, (156, 44));
        assert!(matches!(
            osd_layout.kind,
            OsdKind::Layout {
                active_idx: 1,
                ..
            }
        ));
        let layout_rect = shell.osd_rect();
        assert_eq!(layout_rect.y, shell.layout.topbar.size.h as f32 + 10.0);
        shell.refresh_ui_buffers(&theme);
        assert!(shell.osd_buf.is_some());

        // Workspace OSD
        shell.show_workspace_osd(2, 4, false);
        let osd_ws = shell.osd.clone().expect("workspace OSD active");
        assert_eq!(osd_ws.size.1, 42);
        assert!(matches!(
            osd_ws.kind,
            OsdKind::Workspace {
                active: 2,
                total: 4
            }
        ));
        shell.refresh_ui_buffers(&theme);
        assert!(shell.osd_buf.is_some());

        // Meter OSD (volume step + mute + smooth animation)
        shell.adjust_volume(1.0 / 16.0);
        let osd_vol = shell.osd.clone().expect("volume OSD active");
        assert_eq!(osd_vol.size, (236, 46));
        assert!(matches!(osd_vol.kind, OsdKind::Meter { muted: false, .. }));
        assert_eq!(shell.osd_rect().y, shell.layout.topbar.size.h as f32 + 10.0);
        shell.refresh_ui_buffers(&theme);
        assert!(shell.osd_buf.is_some());

        // Tick animations drives spring-in alpha and downward y_offset toward 0.0
        std::thread::sleep(Duration::from_millis(12));
        assert!(shell.tick_animations());
        let after_tick = shell.osd.as_ref().expect("still visible");
        assert!(after_tick.alpha > 0.0);
        assert!(after_tick.y_offset > -8.0);

        // Mute switches icon to VolumeMuted and muted=true
        shell.toggle_volume_mute();
        let osd_mute = shell.osd.as_ref().expect("mute OSD active");
        assert_eq!(osd_mute.icon, IconKind::VolumeMuted);
        assert!(matches!(osd_mute.kind, OsdKind::Meter { muted: true, .. }));

        // Expiring cleans up OSD and cached buffer cleanly
        if let Some(o) = &mut shell.osd {
            o.expires_at = Instant::now() - Duration::from_millis(10);
        }
        assert!(shell.tick_animations());
        assert!(shell.osd.is_none());
        assert!(shell.osd_buf.is_none());
    }
