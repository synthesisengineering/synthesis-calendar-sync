use crate::client::Worker;
use eframe::egui::{self, Context, Event, PlatformOutput, RawInput, Ui};
use egui::accesskit::{Action, ActionRequest, Node, NodeId};

pub struct Screen {
    ctx: Context,
    pub worker: Worker,
    nodes: Vec<(NodeId, Node)>,
}

impl Screen {
    pub fn new() -> Self {
        let ctx = Context::default();
        ctx.enable_accesskit();
        ctx.style_mut(|s| s.animation_time = 0.0);
        let mut worker = Worker::new(None);
        worker.client = Err("No external providers in this UI test".into());
        Self {
            ctx,
            worker,
            nodes: vec![],
        }
    }

    pub fn frame(&mut self, clicked: Option<&str>, mut panel: impl FnMut(&mut Ui, &mut Worker)) {
        let events = clicked
            .into_iter()
            .map(|name| {
                let (id, _) = self
                    .nodes
                    .iter()
                    .find(|(_, n)| n.label() == Some(name))
                    .unwrap_or_else(|| panic!("Missing accessible control {name}"));
                Event::AccessKitActionRequest(ActionRequest {
                    action: Action::Click,
                    target: *id,
                    data: None,
                })
            })
            .collect();
        let PlatformOutput {
            accesskit_update, ..
        } = self
            .ctx
            .run(
                RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(980., 900.),
                    )),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| panel(ui, &mut self.worker));
                },
            )
            .platform_output;
        self.nodes = accesskit_update.unwrap().nodes;
    }

    pub fn has(&self, text: &str) -> bool {
        self.nodes.iter().any(|(_, n)| {
            n.label().is_some_and(|v| v.contains(text))
                || n.value().is_some_and(|v| v.contains(text))
        })
    }
}
