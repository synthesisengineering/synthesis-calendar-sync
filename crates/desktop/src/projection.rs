//! Owner-only controls for the filtered action. Native account labels and
//! approvals travel over the CLI's private pipe, never on its argument list.
use crate::{
    client::{Job, Worker, words},
    view::{field, list, muted},
};
use eframe::egui::{self, Ui};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use zeroize::Zeroizing;

#[derive(Default)]
pub struct Projection {
    export: bool,
    allowed: BTreeMap<String, String>,
    preview: Option<Value>,
    current: Option<Value>,
    error: Option<String>,
    pending: Option<String>,
    revoke: bool,
}

impl Projection {
    pub fn accept(&mut self, key: &str, result: Result<Value, String>) {
        if self.pending.as_deref() != Some(key) {
            return;
        }
        self.pending = None;
        self.preview = None;
        self.error = None;
        self.current = None;
        self.revoke = false;
        match result {
            Err(e) => self.error = Some(e),
            Ok(data) if data["approval"].is_string() => self.preview = Some(data),
            Ok(data) => self.current = Some(data),
        }
    }
    fn request(&mut self, ui: &Ui, worker: &mut Worker, action: &str, source: &str) {
        let audience = if self.export { "export" } else { "agent" };
        let key = format!("{source}-{audience}-{action}");
        let input = if matches!(action, "preview" | "allow") {
            let mut payload = json!({"source":source,"calendars":self.allowed});
            if action == "allow" {
                let Some(preview) = self.preview.take() else {
                    return;
                };
                payload["approval"] = preview["approval"].clone();
            }
            Some(Zeroizing::new(payload.to_string()))
        } else {
            None
        };
        self.pending = Some(key.clone());
        worker.start(
            ui.ctx(),
            Job::Projection(key),
            "Preparing your filtered agenda",
            words(&["my-agenda", action, "--audience", audience]),
            input,
        );
    }
    pub fn ui(
        &mut self,
        ui: &mut Ui,
        worker: &mut Worker,
        source: &str,
        calendars: &BTreeMap<String, String>,
    ) {
        ui.collapsing("My Agenda · private readers and exports",|ui|{
            if self.pending.is_some(){ui.spinner();return;}
            let mut export=self.export;
            ui.horizontal_wrapped(|ui|{
                ui.selectable_value(&mut export,false,"Read my Synthesis day");
                ui.selectable_value(&mut export,true,"Calendar file");
            });
            if export!=self.export{*self=Self{export,..Default::default()};}
            if self.export{
                muted(ui,"One private .ics file on this computer. Entries are free, with no guests or alerts. Sync refreshes the file. A failed check revokes access and removes the unchanged file. Other apps may retain copies.");
            }else{
                muted(ui,"A local, read-only action for an authorized tool. It gets times and your selected labels. Access to other calendars through the operating system is separate.");
            }
            ui.horizontal_wrapped(|ui|{
                if ui.button("Check access").clicked(){self.request(ui,worker,"status",source);}
                if self.export && ui.button("Refresh file").clicked(){self.request(ui,worker,"refresh",source);}
                if !self.export && ui.button("Read today").clicked(){self.request(ui,worker,"read",source);}
                if ui.button("Revoke access…").clicked(){self.revoke=true;}
            });
            if self.revoke{
                ui.label(if self.export{"Turn off this output and remove only the unmodified local file?"}else{"Turn off the read-only action?"});
                ui.horizontal(|ui|{
                    if ui.button("Revoke").clicked(){self.request(ui,worker,"revoke",source);}
                    if ui.button("Cancel").clicked(){self.revoke=false;}
                });
            }
            if let Some(error)=&self.error{ui.colored_label(ui.visuals().error_fg_color,error);}
            if let Some(current)=&self.current{
                if current["modified"]==true{ui.label("Access revoked. The edited calendar file was left untouched.");}
                else if current["revoked"]==true{ui.label("Access revoked.");}
                else if let Some(path)=current["path"].as_str(){ui.label(format!("Saved {path}"));}
                else if let Some(active)=current["enabled"].as_bool(){
                    ui.strong(if active{"Access enabled"}else{"Access is off"});
                    if let Some(map)=current["policy"]["calendars"].as_object(){
                        for (ep,title) in map{
                            ui.label(format!("{} · {}",calendars.get(ep).unwrap_or(ep),title.as_str().unwrap_or_default()));
                        }
                    }
                }
                show_result(ui,current);
            }
            ui.separator();
            ui.strong("Choose what this reader can see");
            muted(ui, if source=="paired"{"The next 30 days, including today."}else{"Yesterday and 30 days starting today."});
            muted(ui,"Unselected calendars stay private. Choose only calendars you may share. Saving replaces this reader’s previous choices.");
            for (ep,name) in calendars{
                if source=="paired" && ep=="icloud"{continue;}
                ui.push_id(ep,|ui|{
                    let previous=self.allowed.get(ep).cloned().unwrap_or_default();
                    let mut label=previous.clone();
                    egui::ComboBox::from_label(name).selected_text(if label.is_empty(){"Exclude"}else{&label}).show_ui(ui,|ui|{
                        for title in ["","Appointment","Personal appointment","Focus time","Reserved","Meeting","Project meeting"]{
                            ui.selectable_value(&mut label,title.to_owned(),if title.is_empty(){"Exclude"}else{title});
                        }
                    });
                    if label!=previous{
                        self.preview=None;
                        if label.is_empty(){self.allowed.remove(ep);}else{self.allowed.insert(ep.clone(),label);}
                    }
                });
            }
            if ui.add_enabled(!self.allowed.is_empty(),egui::Button::new("Preview filtered events")).clicked(){self.request(ui,worker,"preview",source);}
            if let Some(report)=&self.preview{
                show_result(ui,report);
                if self.export && report["complete"]!=true{ui.label("Review uncertain blocks before publishing a file.");}
                else if ui.button(if self.export{"Save private calendar file"}else{"Allow this read-only action"}).clicked(){
                    self.request(ui,worker,"allow",source);
                }
            }
        });
    }
}

pub fn show_result(ui: &mut Ui, result: &Value) {
    if let Some(t) = result["refreshed_at"].as_str() {
        muted(ui, format!("Last checked · {t}"));
    }
    if !result["items"].is_array() {
        return;
    }
    let rows = list(result, "items");
    ui.strong(format!("{} commitments", rows.len()));
    if result["complete"] == false {
        ui.label("Incomplete view. Check the original calendars before booking.");
    }
    if result["omitted"].is_number() {
        muted(
            ui,
            format!(
                "{} omitted · {} unresolved",
                result["omitted"], result["unresolved"]
            ),
        );
    }
    egui::ScrollArea::vertical()
        .id_salt("projection")
        .max_height(180.)
        .show(ui, |ui| {
            for row in rows {
                ui.label(format!(
                    "{} · {}",
                    crate::agenda::range_label(
                        field(row, "start"),
                        field(row, "end"),
                        row["all_day"] == true
                    ),
                    field(row, "title")
                ));
            }
        });
}
