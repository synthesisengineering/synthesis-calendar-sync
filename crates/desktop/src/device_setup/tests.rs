use super::*;
use egui::accesskit::{Action, ActionRequest, Node, NodeId};
use egui::{Event, OutputCommand, PlatformOutput, RawInput};
use serde_json::json;

// Exercise the same buttons and accessibility actions used by the installed window.
struct Frame {
    output: PlatformOutput,
    request: Option<Request>,
}

impl Frame {
    fn nodes(&self) -> &[(NodeId, Node)] {
        &self.output.accesskit_update.as_ref().unwrap().nodes
    }

    fn click(&self, label: &str) -> Event {
        let (target, _) = self
            .nodes()
            .iter()
            .find(|(_, node)| node.label() == Some(label))
            .unwrap_or_else(|| panic!("The control {label} is missing"));
        Event::AccessKitActionRequest(ActionRequest {
            action: Action::Click,
            target: *target,
            data: None,
        })
    }

    fn contains_text(&self, text: &str) -> bool {
        self.nodes().iter().any(|(_, node)| {
            node.label().is_some_and(|label| label.contains(text))
                || node.value().is_some_and(|value| value.contains(text))
        })
    }

    fn copies(&self) -> Vec<&str> {
        self.output
            .commands
            .iter()
            .filter_map(|command| match command {
                OutputCommand::CopyText(text) => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }
}

fn draw(ctx: &Context, setup: &mut DeviceSetup, state: &Value, event: Option<Event>) -> Frame {
    render(ctx, event, |ui| setup.ui(ui, state, false, false))
}

fn render(
    ctx: &Context,
    event: Option<Event>,
    mut controls: impl FnMut(&mut Ui) -> Option<Request>,
) -> Frame {
    ctx.enable_accesskit();
    let input = RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(980., 740.),
        )),
        events: event.into_iter().collect(),
        ..Default::default()
    };
    let mut request = None;
    let output = ctx
        .run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                if let Some(action) = controls(ui) {
                    request = Some(action);
                }
            });
        })
        .platform_output;
    Frame { output, request }
}

#[test]
fn a_local_google_binding_can_renew_consent_during_an_outage_without_exposing_other_actions() {
    let ctx = Context::default();
    let mut setup = DeviceSetup::default();
    let saved =
        json!({"attached":true,"transport":"google","device":"Home","google_signed_in":true});
    let recovery = render(&ctx, None, |ui| setup.reconnect(ui, Some(&saved), false));
    assert!(recovery.request.is_none());
    assert!(recovery.copies().is_empty());
    for unavailable in [
        "Reveal pairing code",
        "Create private Google Doc",
        "Join with pairing code",
    ] {
        assert!(!recovery.contains_text(unavailable));
    }
    let confirmed = render(&ctx, Some(recovery.click("Reconnect Google")), |ui| {
        setup.reconnect(ui, Some(&saved), false)
    });
    let request = confirmed.request.unwrap();
    assert!(request.job == Job::DeviceGoogleSignIn);
    assert_eq!(request.args, words(&["coordination", "google-sign-in"]));
    assert!(request.private_input.is_none());
    let connected = draw(
        &ctx,
        &mut setup,
        &json!({"attached":true,"transport":"google","can_pair":true}),
        None,
    );
    assert!(connected.contains_text("Reconnect Google"));
    for other in [
        json!({"attached":false,"google_signed_in":true}),
        json!({"attached":true,"transport":"ssh"}),
        Value::Null,
    ] {
        let frame = render(&ctx, None, |ui| setup.reconnect(ui, Some(&other), false));
        assert!(!frame.contains_text("Reconnect Google"));
        assert!(frame.request.is_none());
    }
}

#[test]
fn google_sign_in_only_starts_from_its_button_and_uses_private_input() {
    let ctx = Context::default();
    let mut setup = DeviceSetup::default();
    let fresh = json!({"attached":false,"google_signed_in":false});
    let first = draw(&ctx, &mut setup, &fresh, None);
    assert!(first.request.is_none());
    assert!(first.copies().is_empty());
    assert!(first.contains_text("Create on first computer"));
    assert!(first.contains_text("Join on another computer"));
    assert!(!first.contains_text("Reveal pairing code"));
    let event = first.click("Sign in with Google");
    let sign_in = draw(&ctx, &mut setup, &fresh, Some(event)).request.unwrap();
    assert!(sign_in.job == Job::DeviceGoogleSignIn);
    assert_eq!(sign_in.args, words(&["coordination", "google-sign-in"]));
    assert!(sign_in.private_input.is_none());

    setup.client_id = "fixture-client".into();
    setup.client_secret = Zeroizing::new("fixture-client-private".into());
    let event = draw(&ctx, &mut setup, &fresh, None).click("Sign in with Google");
    let custom = draw(&ctx, &mut setup, &fresh, Some(event)).request.unwrap();
    assert_eq!(
        custom.args,
        words(&[
            "coordination",
            "google-sign-in",
            "--client-id",
            "fixture-client",
            "--secret-stdin"
        ])
    );
    assert_eq!(
        custom.private_input.unwrap().as_str(),
        "fixture-client-private"
    );
    assert!(setup.client_secret.is_empty());
    setup.clear_private_fields();
    assert!(setup.client_id.is_empty());
}

#[test]
fn first_device_creates_and_second_device_joins_only_through_stdin() {
    let ctx = Context::default();
    let state = json!({"attached":false,"google_signed_in":true});
    let mut setup = DeviceSetup {
        name: "Home".into(),
        ..Default::default()
    };
    let event = draw(&ctx, &mut setup, &state, None).click("Create private Google Doc");
    let created = draw(&ctx, &mut setup, &state, Some(event)).request.unwrap();
    assert_eq!(
        created.args,
        words(&["coordination", "google-create", "--device", "Home"])
    );
    assert!(created.private_input.is_none());

    let event = draw(&ctx, &mut setup, &state, None).click("Join on another computer");
    let travel = draw(&ctx, &mut setup, &state, Some(event));
    assert!(travel.request.is_none());
    assert!(!travel.contains_text("Create private Google Doc"));
    setup.name = "Travel".into();
    setup.incoming_code = Zeroizing::new("invented-private-code".into());
    let ready = draw(&ctx, &mut setup, &state, None);
    assert!(!ready.contains_text("invented-private-code"));
    let event = ready.click("Join with pairing code");
    let sent = draw(&ctx, &mut setup, &state, Some(event));
    assert!(sent.copies().is_empty());
    let request = sent.request.unwrap();
    assert_eq!(
        request.args,
        words(&["coordination", "google-join", "--device", "Travel"])
    );
    assert_eq!(
        request.private_input.unwrap().as_str(),
        "invented-private-code"
    );
    assert!(setup.incoming_code.is_empty());
}

#[test]
fn pairing_code_requires_reveal_then_copy_and_discards_cancelled_replies() {
    let ctx = Context::default();
    let state = json!({"attached":true,"transport":"google","can_pair":true});
    let mut setup = DeviceSetup::default();
    let home = draw(&ctx, &mut setup, &state, None);
    assert!(home.request.is_none());
    assert!(!home.contains_text("Copy pairing code"));
    let revealed = draw(
        &ctx,
        &mut setup,
        &state,
        Some(home.click("Reveal pairing code")),
    );
    let request = revealed.request.unwrap();
    assert_eq!(request.args, words(&["coordination", "google-pair-code"]));
    assert!(request.job == Job::DevicePairCode);
    setup.accept_pair_code(Ok(json!({"pairing_code":"invented-home-key"})));
    let visible = draw(&ctx, &mut setup, &state, None);
    assert!(visible.contains_text("invented-home-key"));
    assert!(visible.copies().is_empty());
    let copied = draw(
        &ctx,
        &mut setup,
        &state,
        Some(visible.click("Copy pairing code")),
    );
    assert_eq!(copied.copies(), vec!["invented-home-key"]);
    let hidden = draw(
        &ctx,
        &mut setup,
        &state,
        Some(copied.click("Hide pairing code")),
    );
    assert!(hidden.copies().is_empty());
    let home = draw(&ctx, &mut setup, &state, None);
    assert!(!home.contains_text("invented-home-key"));
    let _ = draw(
        &ctx,
        &mut setup,
        &state,
        Some(home.click("Reveal pairing code")),
    );
    setup.clear_private_fields(); // navigation while the local command is running
    setup.accept_pair_code(Ok(json!({"pairing_code":"invented-late-key"})));
    let away = draw(&ctx, &mut setup, &state, None);
    assert!(!away.contains_text("invented-late-key"));
    assert!(away.copies().is_empty());
}

#[test]
fn existing_or_unknown_connections_offer_no_new_group_and_keep_ssh_and_local_available() {
    let ctx = Context::default();
    let mut setup = DeviceSetup::default();
    for saved in [
        json!({"attached":true,"transport":"ssh","can_pair":true}),
        json!({"attached":true,"transport":"local"}),
        json!({"role":"unknown","error":"offline"}),
        json!({"attached":true,"transport":"google","can_pair":false}),
    ] {
        let frame = draw(&ctx, &mut setup, &saved, None);
        assert!(frame.request.is_none());
        assert!(!frame.contains_text("Create on first computer"));
        assert!(!frame.contains_text("Sign in with Google"));
        assert!(!frame.contains_text("Reveal pairing code"));
    }
    let fresh = json!({"attached":false,"google_signed_in":false});
    setup.name = "Home".into();
    setup.ssh_host = "fixture-host".into();
    setup.local_folder = "fixture-folder".into();
    for (choice, flag, target) in [
        ("SSH host", "--ssh", "fixture-host"),
        (
            "Single computer / local folder",
            "--local",
            "fixture-folder",
        ),
    ] {
        let event = draw(&ctx, &mut setup, &fresh, None).click(choice);
        let transport = draw(&ctx, &mut setup, &fresh, Some(event));
        assert!(transport.request.is_none());
        assert!(!transport.contains_text("Sign in with Google"));
        let attachment = draw(
            &ctx,
            &mut setup,
            &fresh,
            Some(transport.click("Attach as viewer")),
        )
        .request
        .unwrap();
        assert_eq!(
            attachment.args,
            words(&["coordination", "attach", "--device", "Home", flag, target])
        );
    }
}
