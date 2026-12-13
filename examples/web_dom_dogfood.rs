//! Pure `dioxus-web` DOM Lens dogfood example for `<LensHost>` (`W3-S4` / `W3-S5`).
//!
//! Run on web with:
//! `dx serve --web --example web_dom_dogfood --no-default-features --features web-dom --open false --port 8080`
//! and pass optional Hub credentials in query params:
//! `?hub_url=http://127.0.0.1:4747&hub_token=<token>`

#[cfg(not(target_arch = "wasm32"))]
fn main() {
    println!(
        "web_dom_dogfood is a web example. Run with `dx serve --web --example web_dom_dogfood --no-default-features --features web-dom`."
    );
}

#[cfg(target_arch = "wasm32")]
fn main() {
    dioxus::launch(web::App);
}

#[cfg(target_arch = "wasm32")]
mod web {
    use dioxus::prelude::*;
    use lensoxus::web::{probe_web_target_descriptor, web_raf_tick_count};
    use lensoxus::{LensHost, LensHostConfig};
    use web_sys::{ShadowRootInit, ShadowRootMode};

    fn probe_display_contents_bounds() -> (String, String, String) {
        let Some(doc) = web_sys::window().and_then(|w| w.document()) else {
            return ("unavailable".to_string(), "0".to_string(), "0".to_string());
        };
        let Some(el) = doc.get_element_by_id("display-contents-wrap") else {
            return ("missing".to_string(), "0".to_string(), "0".to_string());
        };
        match probe_web_target_descriptor(&el, "web-dom-dogfood") {
            Some(desc) => (
                format!("{:.1} x {:.1}", desc.bounds.width, desc.bounds.height),
                format!("{:.1}", desc.bounds.width),
                format!("{:.1}", desc.bounds.height),
            ),
            None => ("none".to_string(), "0".to_string(), "0".to_string()),
        }
    }

    fn mount_open_shadow_dom() {
        let Some(doc) = web_sys::window().and_then(|w| w.document()) else {
            return;
        };
        let Some(host) = doc.get_element_by_id("shadow-host") else {
            return;
        };
        if host.shadow_root().is_some() {
            return;
        }
        let init = ShadowRootInit::new(ShadowRootMode::Open);
        let Ok(shadow) = host.attach_shadow(&init) else {
            return;
        };
        let Ok(btn) = doc.create_element("button") else {
            return;
        };
        btn.set_id("shadow-btn");
        let _ = btn.set_attribute("type", "button");
        let _ = btn.set_attribute("data-lens-source", "src/shadow_widget.rs:25:5");
        let _ = btn.set_attribute("data-lens-component", "ShadowWidget");
        let _ = btn.set_attribute(
            "style",
            "padding: 10px 18px; border-radius: 8px; border: 1px solid #38bdf8; \
             background: #0369a1; color: #f8fafc; font-size: 13px; font-weight: 600; \
             cursor: pointer;",
        );
        btn.set_text_content(Some("Shadow Button"));
        let _ = shadow.append_child(&btn);
    }

    #[component]
    pub fn App() -> Element {
        let mut click_count = use_signal(|| 0u32);
        let mut chip_visible = use_signal(|| true);
        let mut chip_generation = use_signal(|| 0u32);
        let mut dc_probe_text = use_signal(|| String::from("pending"));
        let mut dc_probe_w = use_signal(|| String::from("0"));
        let mut dc_probe_h = use_signal(|| String::from("0"));
        let mut raf_ticks = use_signal(web_raf_tick_count);

        use_effect(move || {
            mount_open_shadow_dom();
            let (label, w, h) = probe_display_contents_bounds();
            dc_probe_text.set(label);
            dc_probe_w.set(w);
            dc_probe_h.set(h);
        });

        let chip_margin_left = if chip_generation() == 0 { "0px" } else { "24px" };
        let chip_style = format!(
            "display: inline-flex; align-items: center; gap: 6px; padding: 8px 14px; \
             margin-left: {chip_margin_left}; border-radius: 999px; background: #1e293b; \
             border: 1px solid #6366f1; color: #e0e7ff; font-size: 13px; font-weight: 600;"
        );

        let host_config = LensHostConfig {
            surface_id: "web-dom-dogfood".to_string(),
            initial_picker_active: true,
            ..Default::default()
        };

        rsx! {
            LensHost {
                config: host_config,

                div {
                    id: "web-dogfood-page",
                    "data-dx-component": "web_dom_dogfood::App::__DioxusCompRoot",
                    style: "min-height: 100vh; margin: 0; padding: 24px; box-sizing: border-box; \
                            background: #020617; color: #f8fafc; \
                            font-family: ui-sans-serif, system-ui, -apple-system, sans-serif; \
                            display: flex; flex-direction: column; gap: 18px; align-items: flex-start;",

                    h1 {
                        style: "margin: 0; font-size: 18px; font-weight: 700; color: #e2e8f0;",
                        "Lensoxus Pure Web DOM Dogfood"
                    }

                    // Primary interactive card + click-leak guard button (FM-W3.5)
                    div {
                        id: "web-card",
                        role: "region",
                        class: "dogfood-card",
                        "data-dx-source": "src/examples/web_dom_dogfood.rs:100:9",
                        "data-dx-component": "web_dom_dogfood::WebCard::__DioxusComp0",
                        style: "width: 420px; padding: 18px; box-sizing: border-box; \
                                background: #0f172a; border: 1px solid #334155; border-radius: 12px; \
                                display: flex; flex-direction: column; gap: 12px;",

                        div {
                            style: "font-size: 14px; font-weight: 600; color: #cbd5e1;",
                            "Web Card Fixture"
                        }

                        button {
                            id: "web-btn",
                            r#type: "button",
                            role: "button",
                            class: "primary-btn",
                            "data-dx-source": "src/examples/web_dom_dogfood.rs:112:13",
                            "data-dx-component": "web_dom_dogfood::ActionButton::__DioxusComp1",
                            style: "align-self: flex-start; padding: 10px 18px; border-radius: 8px; \
                                    border: 1px solid #3b82f6; background: #2563eb; color: #ffffff; \
                                    font-size: 13px; font-weight: 600; cursor: pointer;",
                            onclick: move |_| {
                                let next = *click_count.peek() + 1;
                                click_count.set(next);
                            },
                            "Primary Web Action"
                        }
                    }

                    // Geometry fixtures: clamped percentage border-radius pill + display: contents wrapper (FM-W3.7)
                    div {
                        style: "display: flex; flex-wrap: wrap; gap: 20px; align-items: center;",

                        div {
                            id: "rounded-pill",
                            class: "pill-fixture",
                            "data-lens-source": "src/examples/rounded_pill.rs:54:7",
                            "data-lens-component": "RoundedPill",
                            style: "border-radius: 50%; width: 140px; height: 48px; \
                                    background: #4f46e5; color: #ffffff; \
                                    display: flex; align-items: center; justify-content: center; \
                                    font-size: 13px; font-weight: 600;",
                            "Rounded Pill"
                        }

                        div {
                            id: "display-contents-container",
                            style: "display: flex; gap: 10px; padding: 8px; border: 1px dashed #475569; border-radius: 8px;",

                            div {
                                id: "display-contents-wrap",
                                "data-dx-source": "src/examples/web_dom_dogfood.rs:150:17",
                                style: "display: contents;",

                                div {
                                    id: "dc-child-a",
                                    style: "width: 72px; height: 36px; border-radius: 6px; background: #0d9488; \
                                            color: #ffffff; display: flex; align-items: center; justify-content: center; \
                                            font-size: 12px;",
                                    "DC-A"
                                }

                                div {
                                    id: "dc-child-b",
                                    style: "width: 84px; height: 44px; border-radius: 6px; background: #0891b2; \
                                            color: #ffffff; display: flex; align-items: center; justify-content: center; \
                                            font-size: 12px;",
                                    "DC-B"
                                }
                            }
                        }
                    }

                    // Open Shadow DOM host fixture (FM-W3.8)
                    div {
                        id: "shadow-section",
                        style: "padding: 12px; border: 1px solid #334155; border-radius: 10px; background: #0f172a;",
                        div {
                            style: "font-size: 12px; color: #94a3b8; margin-bottom: 8px;",
                            "Open Shadow DOM Fixture"
                        }
                        div {
                            id: "shadow-host",
                            style: "display: inline-block; min-width: 140px; min-height: 40px;",
                        }
                    }

                    // Dynamic chip unmount -> orphan -> remount rematch fixture (FM-W3.9)
                    div {
                        id: "dynamic-chip-slot",
                        style: "min-height: 44px; display: flex; align-items: center;",
                        if chip_visible() {
                            div {
                                id: "dynamic-chip",
                                "data-dx-source": "src/examples/web_dom_dogfood.rs:195:17",
                                "data-dx-component": "web_dom_dogfood::DynamicChip::__DioxusComp2",
                                style: "{chip_style}",
                                "Dynamic Chip (gen {chip_generation})"
                            }
                        }
                    }

                    // Scrollable list fixture (verifies native wheel scroll stays unblocked while picking)
                    div {
                        id: "scroll-list",
                        style: "width: 320px; max-height: 110px; overflow-y: auto; \
                                border: 1px solid #334155; border-radius: 8px; background: #0f172a; \
                                padding: 8px; box-sizing: border-box; display: flex; flex-direction: column; gap: 6px;",
                        for idx in 1..=8 {
                            div {
                                key: "{idx}",
                                id: "scroll-item-{idx}",
                                style: "padding: 6px 10px; border-radius: 6px; background: #1e293b; \
                                        font-size: 12px; color: #cbd5e1;",
                                "Scrollable Row #{idx}"
                            }
                        }
                    }

                    // Telemetry & deterministic controls bar (marked with data-lens-overlay so clicking
                    // controls does not disturb the picker or trigger app MutationObserver rAF ticks)
                    div {
                        id: "dogfood-telemetry-bar",
                        "data-lens-overlay": "dogfood-telemetry",
                        style: "width: 620px; padding: 12px 14px; box-sizing: border-box; \
                                background: #0f172a; border: 1px solid #334155; border-radius: 10px; \
                                display: flex; flex-wrap: wrap; gap: 14px; align-items: center; \
                                font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-size: 12px;",

                        span {
                            "Web clicks: "
                            span {
                                id: "web-click-count",
                                style: "color: #38bdf8; font-weight: 700;",
                                "{click_count}"
                            }
                        }

                        span {
                            "display:contents: "
                            span {
                                id: "display-contents-probe",
                                "data-width": "{dc_probe_w}",
                                "data-height": "{dc_probe_h}",
                                style: "color: #34d399; font-weight: 700;",
                                "{dc_probe_text}"
                            }
                        }

                        span {
                            "rAF ticks: "
                            span {
                                id: "lens-raf-ticks",
                                style: "color: #fbbf24; font-weight: 700;",
                                "{raf_ticks}"
                            }
                        }

                        button {
                            id: "refresh-raf-btn",
                            r#type: "button",
                            "data-lens-overlay": "dogfood-control",
                            style: "padding: 4px 10px; border-radius: 6px; border: 1px solid #475569; \
                                    background: #1e293b; color: #f8fafc; cursor: pointer; font-size: 12px;",
                            onclick: move |_| {
                                raf_ticks.set(web_raf_tick_count());
                            },
                            "Refresh rAF"
                        }

                        button {
                            id: "probe-display-contents-btn",
                            r#type: "button",
                            "data-lens-overlay": "dogfood-control",
                            style: "padding: 4px 10px; border-radius: 6px; border: 1px solid #475569; \
                                    background: #1e293b; color: #f8fafc; cursor: pointer; font-size: 12px;",
                            onclick: move |_| {
                                let (label, w, h) = probe_display_contents_bounds();
                                dc_probe_text.set(label);
                                dc_probe_w.set(w);
                                dc_probe_h.set(h);
                            },
                            "Probe DC"
                        }

                        button {
                            id: "toggle-chip-btn",
                            r#type: "button",
                            "data-lens-overlay": "dogfood-control",
                            style: "padding: 4px 10px; border-radius: 6px; border: 1px solid #6366f1; \
                                    background: #312e81; color: #e0e7ff; cursor: pointer; font-size: 12px;",
                            onclick: move |_| {
                                let next = !*chip_visible.peek();
                                if next {
                                    let next_gen = *chip_generation.peek() + 1;
                                    chip_generation.set(next_gen);
                                }
                                chip_visible.set(next);
                            },
                            if chip_visible() { "Unmount Chip" } else { "Remount Chip" }
                        }
                    }
                }
            }
        }
    }
}
