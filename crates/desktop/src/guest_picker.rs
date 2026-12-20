//! Per-draft guest completion. Searches use the selected organizer only.
//! Contacts and directory results never enter the draft or the sync plan.
use crate::view::{PINE, WASH, muted};
use calendar_sync_providers::guest_directory::{
    Book, Directory, DirectoryIssue, Person, Session, valid_email, valid_query,
};
use eframe::egui::{self, Key, RichText, TextEdit, Ui, vec2};
use serde_json::Value;
use std::{
    sync::mpsc,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Access {
    #[default]
    Unknown,
    Ready,
    Off,
    Denied,
    Unavailable,
    Registration,
    Failed,
    Locked,
    Updating,
    Reconnect,
    Offline,
}

#[cfg(all(target_os = "macos", not(feature = "mac-app-store")))]
fn local(query: &str, ask: bool) -> Result<Vec<Person>, Access> {
    use std::ffi::{CString, c_char, c_int};
    unsafe extern "C" {
        fn scs_guest_contacts(
            fragment: *const c_char,
            request: c_int,
            output: *mut u8,
            capacity: usize,
        ) -> c_int;
    }
    let query = CString::new(query).map_err(|_| Access::Failed)?;
    let mut buf = zeroize::Zeroizing::new(vec![0u8; 128 * 1024]);
    // SAFETY: The linked function uses the NUL-terminated query and the buffer
    // only during this call and checks capacity before writing any JSON.
    let n =
        unsafe { scs_guest_contacts(query.as_ptr(), i32::from(ask), buf.as_mut_ptr(), buf.len()) };
    match n {
        -1 => Err(Access::Off),
        -2 => Err(Access::Denied),
        0 => Ok(vec![]),
        n if n > 0 && (n as usize) <= buf.len() => {
            serde_json::from_slice(&buf[..n as usize]).map_err(|_| Access::Failed)
        }
        _ => Err(Access::Failed),
    }
}
#[cfg(any(not(target_os = "macos"), feature = "mac-app-store"))]
fn local(_: &str, _: bool) -> Result<Vec<Person>, Access> {
    Err(Access::Unavailable)
}

// Only the designated desktop app registration belongs to guest search.
// Never enumerate other applications, borrow user tokens, or load OAuth URLs from disk.
#[cfg(target_os = "macos")]
fn local_registration(dir: &std::path::Path) -> Option<(String, Option<String>)> {
    use std::{fs, os::unix::fs::MetadataExt};
    let path = dir.join("google-guest-search.json");
    let root = dir.symlink_metadata().ok()?;
    let file = path.symlink_metadata().ok()?;
    if !root.is_dir()
        || dir.canonicalize().ok()? != dir
        || root.mode() & 0o077 != 0
        || !file.is_file()
        || file.nlink() != 1
        || file.uid() != root.uid()
        || file.mode() & 0o077 != 0
        || !(1..=32768).contains(&file.len())
    {
        return None;
    }
    let data = zeroize::Zeroizing::new(fs::read(&path).ok()?);
    let check = path.symlink_metadata().ok()?;
    if file.dev() != check.dev()
        || file.ino() != check.ino()
        || file.mode() != check.mode()
        || data.len() as u64 != file.len()
        || path.canonicalize().ok()? != path
    {
        return None;
    }
    let value = serde_json::from_slice::<Value>(&data).ok()?;
    if value.as_object()?.len() != 1 {
        return None;
    }
    let client = value.get("installed")?;
    if !client.as_object()?.keys().all(|k| {
        matches!(
            k.as_str(),
            "client_id"
                | "client_secret"
                | "project_id"
                | "auth_uri"
                | "token_uri"
                | "auth_provider_x509_cert_url"
                | "redirect_uris"
                | "javascript_origins"
                | "universe_domain"
        )
    }) {
        return None;
    }
    let id = client["client_id"].as_str()?;
    let key = client["client_secret"].as_str()?;
    let prefix = id.strip_suffix(".apps.googleusercontent.com")?;
    if prefix.is_empty()
        || !prefix
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-')
        || key.trim().is_empty()
        || client["project_id"].as_str()?.trim().is_empty()
        || client["token_uri"] != "https://oauth2.googleapis.com/token"
        || !matches!(
            client["auth_uri"].as_str()?,
            "https://accounts.google.com/o/oauth2/auth"
                | "https://accounts.google.com/o/oauth2/v2/auth"
        )
    {
        return None;
    }
    Some((id.into(), Some(key.into())))
}

fn registration(book: Book) -> Option<(String, Option<String>)> {
    if calendar_sync_providers::STORE_EDITION {
        return None;
    }
    if book == Book::Microsoft {
        return Some((
            option_env!("SCS_MICROSOFT_CLIENT_ID")
                .filter(|s| !s.is_empty())?
                .to_owned(),
            None,
        ));
    }
    #[cfg(target_os = "macos")]
    if let Some(base) = calendar_sync_providers::profile_dirs() {
        let dir = base.data_local_dir().join("registrations");
        if !matches!(dir.join("google-guest-search.json").symlink_metadata(),Err(e) if e.kind()==std::io::ErrorKind::NotFound)
        {
            return local_registration(&dir);
        }
    }
    let id = option_env!("SCS_GOOGLE_CLIENT_ID").filter(|s| !s.is_empty())?;
    let secret = option_env!("SCS_GOOGLE_DESKTOP_SECRET").filter(|s| !s.is_empty())?;
    Some((id.into(), Some(secret.into())))
}

#[cfg(target_os = "macos")]
pub(super) fn verify_registration() -> Result<(), String> {
    if calendar_sync_providers::BUILD_MODE.disposable_calendars()
        || registration(Book::Workspace).is_none()
    {
        return Err("Google guest search needs a valid desktop app registration.".into());
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Status,
    Unlock,
    Connect,
    Search,
    Forget,
}
type Hits = Result<Vec<Person>, Access>;
struct Response {
    query: String,
    action: Action,
    hits: Hits,
    session: Option<Session>,
}
#[derive(Default)]
struct Source {
    state: Access,
    running: Option<mpsc::Receiver<Response>>,
    rows: Vec<Person>,
    done: String,
    session: Option<Session>,
}
fn issue(e: anyhow::Error) -> Access {
    match e.downcast_ref::<DirectoryIssue>() {
        Some(DirectoryIssue::Locked) => Access::Locked,
        Some(DirectoryIssue::Busy) => Access::Updating,
        Some(DirectoryIssue::NotConnected) => Access::Off,
        Some(DirectoryIssue::Reconnect) => Access::Reconnect,
        _ => Access::Failed,
    }
}

#[cfg(target_os = "macos")]
fn guest_item(
    service: &str,
    key: &str,
    operation: Option<calendar_sync_providers::guest_directory::SilentItem<'_>>,
) -> anyhow::Result<Vec<u8>> {
    use calendar_sync_providers::guest_directory::SilentItem;
    use std::ffi::{CString, c_char, c_int};
    unsafe extern "C" {
        fn scs_guest_item(
            service: *const c_char,
            account: *const c_char,
            op: c_int,
            input: *const u8,
            length: usize,
            out: *mut u8,
            capacity: usize,
        ) -> c_int;
    }
    let service = CString::new(service)?;
    let account = CString::new(key)?;
    let (op, bytes): (c_int, &[u8]) = match operation {
        None => (0, &[]),
        Some(SilentItem::Read) => (1, &[]),
        Some(SilentItem::Add(data)) => (2, data),
        Some(SilentItem::Replace(data)) => (3, data),
        Some(SilentItem::Delete) => (4, &[]),
    };
    let read = op == 1;
    let mut data = vec![0; if read { 1600 } else { 0 }];
    let out = if read {
        data.as_mut_ptr()
    } else {
        std::ptr::null_mut()
    };
    // SAFETY: The bridge reads both C strings during this call only and bounds
    // both buffers to their lengths. Only reads have a writable buffer.
    let n = unsafe {
        scs_guest_item(
            service.as_ptr(),
            account.as_ptr(),
            op,
            bytes.as_ptr(),
            bytes.len(),
            out,
            data.len(),
        )
    };
    match n {
        -1 => Err(DirectoryIssue::NotConnected.into()),
        -2 => Err(DirectoryIssue::Locked.into()),
        n if n >= 0 && n as usize <= data.len() => {
            data.truncate(n as usize);
            Ok(data)
        }
        _ => anyhow::bail!("Directory item unavailable"),
    }
}
#[cfg(target_os = "macos")]
fn probe(book: &Directory) -> Hits {
    let (service, id) = book.credential_selector().map_err(issue)?;
    guest_item(service, &id, None).map_err(issue)?;
    Ok(vec![])
}
#[cfg(not(target_os = "macos"))]
fn probe(book: &Directory) -> Hits {
    if book.connected().map_err(issue)? {
        Ok(vec![])
    } else {
        Err(Access::Off)
    }
}
fn silent_session(book: &Directory) -> anyhow::Result<Session> {
    #[cfg(target_os = "macos")]
    {
        book.session_silently(|service, id, op| guest_item(service, id, Some(op)))
    }
    #[cfg(not(target_os = "macos"))]
    {
        book.session()
    }
}

fn perform(
    directory: Option<Directory>,
    session: &mut Option<Session>,
    action: Action,
    q: &str,
) -> Hits {
    if action == Action::Search && !valid_query(q) {
        return Ok(vec![]);
    }
    let Some(book) = directory else {
        return local(q, action == Action::Connect);
    };
    match action {
        Action::Status => probe(&book),
        Action::Unlock => {
            *session = Some(book.session().map_err(issue)?);
            Ok(vec![])
        }
        Action::Connect => {
            let (id, secret) = registration(book.book).ok_or(Access::Registration)?;
            book.connect(id, secret, |url| {
                webbrowser::open(url)?;
                Ok(())
            })
            .map_err(|error| match issue(error) {
                Access::Updating => Access::Updating,
                _ => Access::Denied,
            })?;
            Ok(vec![])
        }
        Action::Forget => {
            *session = None;
            book.forget().map_err(issue)?;
            Err(Access::Off)
        }
        Action::Search => {
            Session::lookup(session, &book, q, || silent_session(&book)).map_err(issue)
        }
    }
}
impl Source {
    fn clear_hits(&mut self) {
        self.rows.clear();
        self.done.clear();
    }
    fn start(&mut self, ctx: &egui::Context, dir: Option<Directory>, action: Action, q: &str) {
        if self.running.is_some()
            || cfg!(test)
            || calendar_sync_providers::BUILD_MODE.disposable_calendars()
        {
            return;
        }
        self.clear_hits();
        let (tx, rx) = mpsc::channel();
        let query = q.to_owned();
        let mut session = self.session.take();
        let repaint = ctx.clone();
        self.running = Some(rx);
        if std::thread::Builder::new()
            .name("calendar-guest-search".into())
            .spawn(move || {
                let hits = perform(dir, &mut session, action, &query);
                let _ = tx.send(Response {
                    query,
                    action,
                    hits,
                    session,
                });
                repaint.request_repaint();
            })
            .is_err()
        {
            self.running = None;
            self.state = Access::Failed;
        }
    }
    fn poll(&mut self, q: &str) {
        let Some(rx) = &self.running else { return };
        match rx.try_recv() {
            Ok(reply) => {
                self.running = None;
                self.session = reply.session;
                if reply.action == Action::Search && reply.query != q {
                    return;
                }
                match reply.hits {
                    Ok(rows) => {
                        self.state = Access::Ready;
                        self.rows = rows;
                        self.done = reply.query;
                    }
                    Err(reason) => {
                        self.state = reason;
                        self.clear_hits();
                    }
                }
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                self.running = None;
                self.state = Access::Failed;
            }
            Err(mpsc::TryRecvError::Empty) => (),
        }
    }
}

/// A Mac upgrade can leave an existing sign-in locked. Show what the OS
/// actually reports without a search, a token read, or an interactive grant.
#[cfg(target_os = "macos")]
#[derive(Default)]
pub(crate) struct GuestHealth {
    selected: Option<Directory>,
    contacts: Source,
    directory: Source,
}

#[cfg(target_os = "macos")]
impl GuestHealth {
    pub(crate) fn show(
        &mut self,
        ui: &mut Ui,
        accounts: &[String],
        providers: &std::collections::BTreeMap<String, Value>,
    ) {
        let books: Vec<_> = accounts
            .iter()
            .filter_map(|id| directory(id, providers.get(id)))
            .collect();
        let previous = self.selected.clone();
        if !self.selected.as_ref().is_some_and(|d| books.contains(d)) {
            self.selected = books.first().cloned();
        }
        crate::view::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.heading("Guest suggestions");
            ui.horizontal_wrapped(|ui| {
                if let Some(selected) = &self.selected {
                    egui::ComboBox::from_id_salt("guest-health-account")
                        .selected_text(&selected.email)
                        .show_ui(ui, |ui| {
                            for account in &books {
                                ui.selectable_value(&mut self.selected, Some(account.clone()), &account.email);
                            }
                        });
                }
                if previous != self.selected {
                    self.directory = Source::default();
                }
                self.contacts.poll("");
                self.directory.poll("");
                let busy = self.contacts.running.is_some() || self.directory.running.is_some();
                if ui.add_enabled(!busy, egui::Button::new("Check guest access")).clicked() {
                    self.contacts.start(ui.ctx(), None, Action::Status, "");
                    if let Some(book) = self.selected.clone() {
                        self.directory.start(ui.ctx(), Some(book), Action::Status, "");
                    }
                }
                if busy { ui.spinner(); }
            });
            muted(ui, "Check local permissions and the saved sign-in without searching contacts or requesting access.");
            let label = |ui: &mut Ui, name: &str, source: &Source, local: bool| {
                let message = match source.state {
                    _ if source.running.is_some() => "Checking…",
                    Access::Unknown => "Not checked",
                    Access::Ready if local => "Access allowed",
                    Access::Ready => "Saved sign-in found",
                    Access::Off if local => "Choose Use Mac Contacts in the guest field.",
                    Access::Denied if local => "Allow access in System Settings → Privacy & Security → Contacts.",
                    Access::Off => "Connect this account in the guest field.",
                    Access::Locked => "Choose Use saved sign-in in the guest field to unlock Keychain access.",
                    Access::Updating => "Another window is updating access. Check again shortly.",
                    _ => "Couldn’t check access. Try again.",
                };
                ui.horizontal_wrapped(|ui| { ui.strong(name); ui.label(message); });
            };
            label(ui, "Mac Contacts", &self.contacts, true);
            if let Some(book) = &self.selected {
                label(ui, book_label(book.book), &self.directory, false);
            }
        });
    }
}

fn book_label(book: Book) -> &'static str {
    match book {
        Book::Microsoft => "Microsoft directory",
        Book::GoogleContacts => "Google Contacts",
        Book::Workspace => "Workspace directory",
    }
}

#[derive(Default)]
pub(super) struct Picker {
    owner: Option<Directory>,
    endpoint: String,
    query: String,
    due: Option<Instant>,
    device: Source,
    server: Source,
    highlighted: Option<String>,
    dismissed: bool,
    manual_error: bool,
}
fn directory(endpoint: &str, provider: Option<&Value>) -> Option<Directory> {
    let email = provider
        .map_or(Some(endpoint), |p| p["identity"].as_str())?
        .trim()
        .to_lowercase();
    if !valid_email(&email) {
        return None;
    }
    let book = match provider.and_then(|p| p["kind"].as_str()) {
        Some("outlook") => Book::Microsoft,
        Some("google") | None
            if email.ends_with("@gmail.com") || email.ends_with("@googlemail.com") =>
        {
            Book::GoogleContacts
        }
        Some("google") | None => Book::Workspace,
        _ => return None,
    };
    Some(Directory { email, book })
}
pub(super) fn addresses(text: &str) -> impl Iterator<Item = &str> {
    text.split([',', ';', ' ', '\n', '\t'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
}
fn excluded(email: &str, owner: &str, guests: &str) -> bool {
    owner.eq_ignore_ascii_case(email) || addresses(guests).any(|e| e.eq_ignore_ascii_case(email))
}
pub(super) fn valid_list(addresses: &[&str], owner: &str) -> bool {
    addresses.len() <= 200
        && addresses.iter().enumerate().all(|(i, e)| {
            valid_email(e)
                && !e.eq_ignore_ascii_case(owner)
                && !addresses[..i].iter().any(|x| x.eq_ignore_ascii_case(e))
        })
}
fn add(guests: &mut String, input: &mut String, owner: &str, value: &str) -> bool {
    let entries = addresses(value).collect::<Vec<_>>();
    if entries.is_empty()
        || !valid_list(&entries, owner)
        || entries.iter().any(|e| excluded(e, owner, guests))
        || addresses(guests).count() + entries.len() > 200
    {
        return false;
    }
    if !guests.is_empty() {
        guests.push_str(", ");
    }
    guests.push_str(&entries.join(", "));
    input.clear();
    true
}
#[derive(Clone)]
struct Suggestion {
    name: String,
    email: String,
    source: &'static str,
}
fn ranked(
    owner: &str,
    guests: &str,
    query: &str,
    local: &[Person],
    remote: &[Person],
    label: &'static str,
) -> Vec<Suggestion> {
    let query = query.to_lowercase();
    let mut seen = std::collections::BTreeSet::new();
    let mut result = vec![];
    for (people, source) in [(local, "Mac Contacts"), (remote, label)] {
        for p in people {
            let email = p.email.trim();
            if !valid_email(email)
                || excluded(email, owner, guests)
                || !seen.insert(email.to_lowercase())
            {
                continue;
            }
            let name = p.name.split_whitespace().collect::<Vec<_>>().join(" ");
            let name = if name.is_empty()
                || name
                    .chars()
                    .any(|c| matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}'))
            {
                email.into()
            } else {
                name
            };
            let n = name.to_lowercase();
            let e = email.to_lowercase();
            let score = if query == e || query == n {
                0
            } else if n.starts_with(&query) || e.starts_with(&query) {
                1
            } else {
                2
            };
            result.push((
                (score, n, e),
                Suggestion {
                    name,
                    email: email.into(),
                    source,
                },
            ));
        }
    }
    result.sort_by(|a, b| a.0.cmp(&b.0));
    // A crowded local address book must not obscure all directory results.
    if let Some(i) = result.iter().position(|r| r.1.source != result[0].1.source)
        && i >= 6
    {
        result.swap(5, i);
    }
    result.into_iter().take(6).map(|x| x.1).collect()
}

impl Picker {
    fn bind(&mut self, endpoint: &str, owner: Option<Directory>, input: &str) {
        if self.endpoint != endpoint || self.owner != owner {
            // Drop the previous channels and results. Even an in-flight reply
            // cannot populate this account. Require new typing after a switch.
            *self = Self {
                owner,
                endpoint: endpoint.into(),
                query: input.trim().into(),
                dismissed: !input.is_empty(),
                ..Default::default()
            };
        }
    }
    fn set_query(&mut self, input: &str) {
        let q = input.trim();
        if q != self.query {
            self.query = q.to_owned();
            self.highlighted = None;
            self.dismissed = false;
            self.manual_error = false;
            self.device.clear_hits();
            self.server.clear_hits();
            self.due = valid_query(q).then(|| Instant::now() + Duration::from_millis(220));
        }
    }
    fn status(&mut self, ui: &mut Ui, label: &str) {
        let ctx = ui.ctx().clone();
        ui.horizontal_wrapped(|ui|{
            match self.device.state{
                Access::Off=>{
                    if ui.small_button("Use Mac Contacts").on_hover_text("Search names and addresses in Contacts on this Mac. Only chosen addresses go into invitations.").clicked(){
                        self.device.start(&ctx,None,Action::Connect,"");
                    }
                }
                Access::Denied=>{
                    muted(ui,"Allow Contacts in System Settings → Privacy & Security → Contacts.");
                    if ui.small_button("Check again").clicked(){self.device.start(&ctx,None,Action::Status,"");}
                },
                Access::Ready=>muted(ui,"Mac Contacts"),
                Access::Failed=>{if ui.small_button("Retry Mac Contacts").clicked(){self.device.start(&ctx,None,Action::Status,"");}}
                Access::Offline=>muted(ui,"Mac Contacts unavailable"),
                _=>()
            };
            if self.owner.is_none(){return}
            if self.server.running.is_some() && self.server.state!=Access::Ready {
                ui.spinner();muted(ui,"Checking access…");return;
            }
            match self.server.state{
                Access::Updating=>{
                    muted(ui,"Another window is updating guest access.");
                    if ui.small_button("Check again").clicked(){self.server.start(&ctx,self.owner.clone(),Action::Status,"");}
                }
                Access::Locked=>{
                    muted(ui,"Your saved directory sign-in needs Keychain access.");
                    if ui.small_button("Use saved sign-in").clicked(){self.server.start(&ctx,self.owner.clone(),Action::Unlock,"");}
                }
                Access::Failed=>{
                    muted(ui,"Directory unavailable. Your sign-in is still saved.");
                    if ui.small_button("Retry").clicked(){self.server.start(&ctx,self.owner.clone(),Action::Status,"");}
                }
                Access::Off|Access::Denied|Access::Reconnect=>{
                    if self.server.state==Access::Denied{muted(ui,"Sign-in did not complete. Use the calendar account.")}
                    let action=if self.server.state==Access::Reconnect{"Reconnect"}else{"Connect"};
                    if ui.small_button(format!("{action} {label}")).on_hover_text("Sign in for read-only name and email search. Calendar permissions stay unchanged.").clicked(){
                        self.server.start(&ctx,self.owner.clone(),Action::Connect,"");
                    }
                },
                Access::Ready=>{muted(ui,label);}
                Access::Registration=>{
                    muted(ui,"This provider needs a desktop app registration. You can still select local contacts or type addresses.");
                    if ui.small_button("Check registration again").clicked(){self.server.start(&ctx,self.owner.clone(),Action::Connect,"");}
                },
                Access::Offline=>muted(ui,"Directory paused while offline"),
                _=>()
            }
            if matches!(self.server.state,Access::Ready|Access::Failed) && self.server.running.is_none()
                && ui.small_button("Disconnect").on_hover_text("Forget directory access on this computer. Keep calendar sync and guests.").clicked(){
                self.server.start(&ctx,self.owner.clone(),Action::Forget,"");
            }
        });
    }
    pub(super) fn show(
        &mut self,
        ui: &mut Ui,
        endpoint: &str,
        provider: Option<&Value>,
        guests: &mut String,
        input: &mut String,
        online: bool,
    ) {
        self.bind(endpoint, directory(endpoint, provider), input);
        let owner = self
            .owner
            .as_ref()
            .map(|v| v.email.clone())
            .unwrap_or_else(|| endpoint.to_owned());
        let label = book_label(self.owner.as_ref().map_or(Book::Workspace, |d| d.book));
        let ctx = ui.ctx().clone();
        let id = ui.make_persistent_id("guest-lookup");
        let focused = ui.memory(|m| m.has_focus(id));
        let label_id = ui.strong("Invite guests").id;
        if !guests.is_empty() {
            let mut remove = None;
            ui.horizontal_wrapped(|ui| {
                for (i, address) in addresses(guests).enumerate() {
                    if ui
                        .add(
                            egui::Button::new(RichText::new(format!("{address}   ×")).color(PINE))
                                .fill(WASH)
                                .corner_radius(9.0),
                        )
                        .on_hover_text(format!("Remove {address} from this draft"))
                        .clicked()
                    {
                        remove = Some(i);
                    }
                }
            });
            if let Some(index) = remove {
                *guests = addresses(guests)
                    .enumerate()
                    .filter_map(|(i, s)| (i != index).then_some(s))
                    .collect::<Vec<_>>()
                    .join(", ");
            }
        }
        self.set_query(input);
        let mut accept = None;
        let mut manual = false;
        let mut step = 0;
        if focused && !input.is_empty() {
            ui.input_mut(|i| {
                let plain = egui::Modifiers::NONE;
                if i.consume_key(plain, Key::Escape) {
                    self.dismissed = true;
                    self.highlighted = None;
                }
                if !self.dismissed {
                    if i.consume_key(plain, Key::ArrowDown) {
                        step = 1;
                    }
                    if i.consume_key(plain, Key::ArrowUp) {
                        step = -1;
                    }
                }
                if i.consume_key(plain, Key::Enter)
                    || (self.highlighted.is_some() && i.consume_key(plain, Key::Tab))
                {
                    if let Some(chosen) = &self.highlighted {
                        accept = Some(chosen.clone());
                    } else {
                        manual = true;
                    }
                }
            });
        }
        let field = ui
            .horizontal(|ui| {
                let width = (ui.available_width() - 73.).max(100.);
                let r = ui
                    .add(
                        TextEdit::singleline(input)
                            .id(id)
                            .desired_width(width)
                            .char_limit(8192)
                            .hint_text("Name or email address")
                            .margin(vec2(9., 6.)),
                    )
                    .labelled_by(label_id);
                if ui
                    .add_enabled(!input.is_empty(), egui::Button::new("Add"))
                    .clicked()
                {
                    manual = true;
                }
                r
            })
            .inner;
        if field.changed() {
            accept = None;
            self.set_query(input);
            if input.ends_with([',', ';']) && addresses(input).all(valid_email) {
                manual = true;
            }
        }
        if field.has_focus() || field.changed() {
            if self.device.state == Access::Unknown {
                if cfg!(target_os = "macos") {
                    self.device.start(&ctx, None, Action::Status, "");
                } else {
                    self.device.state = Access::Unavailable;
                }
            }
            if self.server.state == Access::Unknown && online && self.owner.is_some() {
                self.server
                    .start(&ctx, self.owner.clone(), Action::Status, "");
            }
        }
        self.device.poll(&self.query);
        self.server.poll(&self.query);
        if !online {
            self.server = Source {
                state: Access::Offline,
                ..Default::default()
            };
        } else if self.server.state == Access::Offline {
            self.server = Source::default();
        }
        if !self.dismissed
            && let Some(when) = self.due
        {
            let now = Instant::now();
            if when > now {
                ctx.request_repaint_after(when - now);
            } else if ui.is_enabled() {
                for (source, d) in [
                    (&mut self.device, None),
                    (&mut self.server, self.owner.clone()),
                ] {
                    if source.state == Access::Ready && source.done != self.query {
                        source.start(&ctx, d, Action::Search, &self.query);
                    }
                }
            }
        }
        let hits = ranked(
            &owner,
            guests,
            &self.query,
            &self.device.rows,
            &self.server.rows,
            label,
        );
        if !self.dismissed && !hits.is_empty() {
            if step != 0 {
                let n = hits.len();
                let current = hits
                    .iter()
                    .position(|s| Some(&s.email) == self.highlighted.as_ref());
                let i = match (current, step) {
                    (None, 1) => 0,
                    (None, _) => n - 1,
                    (Some(i), 1) => (i + 1) % n,
                    (Some(i), _) => (i + n - 1) % n,
                };
                self.highlighted = Some(hits[i].email.clone());
            }
            for hit in &hits {
                let active = self.highlighted.as_ref() == Some(&hit.email);
                let text = if hit.name == hit.email {
                    format!("{}   ·   {}", hit.email, hit.source)
                } else {
                    format!("{}   ·   {}\n{}", hit.name, hit.source, hit.email)
                };
                let response = ui.add_sized(
                    [ui.available_width(), 38.],
                    egui::Button::new(text).selected(active).wrap(),
                );
                if response.clicked() {
                    accept = Some(hit.email.clone());
                }
                if active && step != 0 {
                    response.scroll_to_me(None);
                }
            }
        }
        if self.device.running.is_some() || self.server.running.is_some() {
            ctx.request_repaint_after(Duration::from_millis(120));
        }
        if let Some(value) = accept
            .filter(|v| hits.iter().any(|h| h.email == *v))
            .or_else(|| manual.then(|| input.clone()))
        {
            self.manual_error = !add(guests, input, &owner, &value);
            if !self.manual_error {
                self.set_query(input);
            }
            field.request_focus();
        }
        if !self.dismissed
            && valid_query(&self.query)
            && hits.is_empty()
            && self.device.running.is_none()
            && self.server.running.is_none()
            && [&self.device, &self.server]
                .iter()
                .any(|s| s.state == Access::Ready && s.done == self.query)
        {
            muted(
                ui,
                "No matching guests. Try another name or enter an email address.",
            );
        }
        if self.manual_error {
            ui.colored_label(
                egui::Color32::DARK_RED,
                "Choose a suggestion or add a complete, new email address.",
            );
        }
        if self.device.state != Access::Unknown || self.server.state != Access::Unknown {
            self.status(ui, label);
            if matches!(
                self.server.state,
                Access::Ready | Access::Off | Access::Denied
            ) {
                muted(
                    ui,
                    if self.server.state == Access::Ready {
                        format!("Searches use {owner} only for online results.")
                    } else {
                        format!("Connect to search names online as {owner}.")
                    },
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_ui::Screen;
    use serde_json::json;
    const ME: &str = "host@company.invalid";
    const FIRST: &str = "avery@example.invalid";
    const SECOND: &str = "avery@company.invalid";
    fn person(email: &str) -> Person {
        Person {
            name: "Avery Lane".into(),
            email: email.into(),
        }
    }
    #[cfg(target_os = "macos")]
    #[test]
    fn upgrade_health_never_attributes_a_saved_sign_in_to_another_calendar() {
        let mut screen = Screen::new();
        let mut panel = GuestHealth::default();
        let books = std::collections::BTreeMap::new();
        let render = |s: &mut Screen, panel: &mut GuestHealth, email: &str| {
            s.frame(None, |ui, _| panel.show(ui, &[email.to_owned()], &books));
            assert!(s.worker.last_args.is_none());
        };
        render(&mut screen, &mut panel, ME);
        assert!(screen.has("Check guest access") && screen.has("Not checked"));
        panel.contacts.state = Access::Ready;
        panel.directory.state = Access::Ready;
        render(&mut screen, &mut panel, ME);
        assert!(screen.has("Access allowed") && screen.has("Saved sign-in found"));
        panel.directory.state = Access::Locked;
        render(&mut screen, &mut panel, ME);
        assert!(screen.has("Use saved sign-in") && !screen.has("Saved sign-in found"));
        render(&mut screen, &mut panel, FIRST);
        assert!(screen.has("Not checked") && !screen.has("Use saved sign-in"));
        assert!(panel.directory.session.is_none() && panel.directory.rows.is_empty());
    }

    #[test]
    fn cold_and_upgraded_pickers_reuse_both_sources_without_requesting_consent() {
        for _launch in ["cold", "upgrade"] {
            let mut picker = Picker::default();
            let owner = Directory {
                book: Book::Workspace,
                email: ME.into(),
            };
            picker.bind("account", Some(owner), "");
            for source in [&mut picker.device, &mut picker.server] {
                let (tx, rx) = mpsc::channel();
                source.running = Some(rx);
                tx.send(Response {
                    query: String::new(),
                    action: Action::Status,
                    hits: Ok(vec![]),
                    session: None,
                })
                .unwrap();
                source.poll("");
                assert!(source.state == Access::Ready);
            }
            picker.set_query("Ave");
            let hits = ranked(
                ME,
                "",
                "Ave",
                &[person(FIRST)],
                &[person(SECOND)],
                "Directory",
            );
            assert_eq!(hits.len(), 2);
            assert!(picker.device.state == Access::Ready && picker.server.state == Access::Ready);
        }
        assert!(issue(DirectoryIssue::Locked.into()) == Access::Locked);
        assert!(issue(DirectoryIssue::Busy.into()) == Access::Updating);
        assert!(issue(DirectoryIssue::Reconnect.into()) == Access::Reconnect);
        assert!(issue(anyhow::anyhow!("unavailable")) == Access::Failed);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn choose_only_the_explicit_private_desktop_registration() {
        use std::{
            fs,
            io::Write,
            os::unix::fs::{DirBuilderExt, OpenOptionsExt, symlink},
        };
        let folder = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "scs-reg-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap()
        ));
        fs::DirBuilder::new().mode(0o700).create(&folder).unwrap();
        let other = folder.join("unrelated.json");
        let file = folder.join("google-guest-search.json");
        let registration = json!({"installed":{"client_id":"fixture.apps.googleusercontent.com","project_id":"fixture","client_secret":"invented","token_uri":"https://oauth2.googleapis.com/token","auth_uri":"https://accounts.google.com/o/oauth2/auth"}});
        let save = |p: &std::path::Path, v: &Value| {
            let mut f = fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(p)
                .unwrap();
            f.write_all(v.to_string().as_bytes()).unwrap();
        };
        save(&other, &registration);
        assert!(local_registration(&folder).is_none());
        symlink(&other, &file).unwrap();
        assert!(local_registration(&folder).is_none());
        fs::remove_file(&file).unwrap();
        for bad in [
            json!({"web":registration["installed"]}),
            json!({"installed":registration["installed"],"token":"fixture"}),
        ] {
            save(&file, &bad);
            assert!(local_registration(&folder).is_none());
            fs::remove_file(&file).unwrap();
        }
        save(&file, &registration);
        assert!(local_registration(&folder).is_some());
        fs::remove_file(&file).unwrap();
        fs::remove_file(&other).unwrap();
        fs::remove_dir(&folder).unwrap();
    }

    #[test]
    fn one_address_once_distinct_people_and_both_books_visible() {
        let mut local = vec![person(ME), person("already@company.invalid"), person(FIRST)];
        local.extend((0..8).map(|i| person(&format!("a{i}@example.invalid"))));
        let online = [
            person("AVERY@example.invalid"),
            person(SECOND),
            person("invalid"),
        ];
        let rows = ranked(
            ME,
            "ALREADY@company.invalid",
            "Avery",
            &local,
            &online,
            "Directory",
        );
        assert_eq!(rows.len(), 6);
        assert!(
            rows.iter()
                .any(|r| r.email == SECOND && r.source == "Directory")
        );
        assert!(rows.iter().all(|r| r.email != ME
            && r.email != "already@company.invalid"
            && r.email != "invalid"));
        let rows = ranked(ME, "", "Avery", &[person(FIRST)], &online, "Directory");
        assert_eq!(rows.len(), 2);
        assert!(
            rows.iter()
                .any(|r| r.email == FIRST && r.source == "Mac Contacts")
        );
    }
    #[test]
    fn no_partial_or_implicit_guest_and_no_partial_paste() {
        let mut guests = String::new();
        let mut input = "Av".to_owned();
        for invalid in [
            ME,
            "Av",
            "a@company.invalid, Av",
            "a@company.invalid, A@company.invalid",
        ] {
            assert!(!add(&mut guests, &mut input, ME, invalid));
            assert_eq!(input, "Av");
            assert!(guests.is_empty());
        }
        assert!(add(
            &mut guests,
            &mut input,
            ME,
            &format!("{FIRST};{SECOND}")
        ));
        assert!(input.is_empty());
        assert!(!add(&mut guests, &mut input, ME, FIRST));
        assert_eq!(guests, format!("{FIRST}, {SECOND}"));
    }
    #[test]
    fn account_change_forgets_results_and_ignores_late_search() {
        let mut picker = Picker::default();
        picker.bind(ME, directory(ME, None), "");
        assert_eq!(picker.owner.as_ref().unwrap().book, Book::Workspace);
        let (tx, rx) = mpsc::channel();
        picker.server.running = Some(rx);
        picker.set_query("Av");
        tx.send(Response {
            query: "Ax".into(),
            action: Action::Search,
            hits: Ok(vec![person(FIRST)]),
            session: None,
        })
        .unwrap();
        picker.server.poll("Av");
        assert!(picker.server.rows.is_empty());
        let (tx, rx) = mpsc::channel();
        picker.server.running = Some(rx);
        picker.device.rows.push(person(FIRST));
        picker.highlighted = Some(FIRST.into());
        let provider = json!({"kind":"outlook","identity":"other@company.invalid"});
        picker.bind("a", directory("a", Some(&provider)), "Av");
        assert!(picker.dismissed && picker.due.is_none() && picker.highlighted.is_none());
        assert!(picker.device.rows.is_empty() && picker.server.rows.is_empty());
        assert!(
            tx.send(Response {
                query: "Av".into(),
                action: Action::Search,
                hits: Ok(vec![person(FIRST)]),
                session: None
            })
            .is_err()
        );
        assert_eq!(picker.owner.unwrap().book, Book::Microsoft);
        assert_eq!(
            directory("sample@gmail.com", None).unwrap().book,
            Book::GoogleContacts
        );
        assert!(directory("a", Some(&json!({"kind":"icloud","identity":ME}))).is_none());
    }
    #[test]
    fn explicit_pick_and_remove_through_editor_controls() {
        let mut screen = Screen::new();
        let mut picker = Picker::default();
        picker.bind(ME, directory(ME, None), "");
        let mut guests = String::new();
        let mut input = "Av".to_string();
        picker.set_query(&input);
        for (source, address) in [(&mut picker.device, FIRST), (&mut picker.server, SECOND)] {
            source.state = Access::Ready;
            source.done = input.clone();
            source.rows = vec![person(address)];
        }
        let mut frame = |s: &mut Screen, click: Option<&str>, g: &mut String, t: &mut String| {
            s.frame(click, |ui, _| picker.show(ui, ME, None, g, t, true));
        };
        frame(&mut screen, None, &mut guests, &mut input);
        assert!(screen.has(FIRST) && screen.has(SECOND));
        assert!(guests.is_empty());
        frame(
            &mut screen,
            Some("Avery Lane   ·   Workspace directory\navery@company.invalid"),
            &mut guests,
            &mut input,
        );
        assert_eq!(guests, SECOND);
        assert!(input.is_empty());
        frame(&mut screen, None, &mut guests, &mut input);
        assert!(!screen.has(FIRST));
        frame(
            &mut screen,
            Some("avery@company.invalid   ×"),
            &mut guests,
            &mut input,
        );
        assert!(guests.is_empty());
    }
    #[test]
    fn no_directory_when_offline_and_no_lookup_in_invented_ui() {
        let mut screen = Screen::new();
        let mut p = Picker::default();
        let (mut guests, mut query) = (String::new(), "Av".to_owned());
        p.bind(ME, directory(ME, None), "");
        p.set_query(&query);
        p.device.state = Access::Denied;
        p.server.state = Access::Ready;
        p.server.rows.push(person(SECOND));
        screen.frame(None, |ui, _| {
            p.show(ui, ME, None, &mut guests, &mut query, false)
        });
        assert!(screen.has("Contacts") && screen.has("offline") && !screen.has(SECOND));
        assert!(p.server.rows.is_empty());
        assert!(guests.is_empty() && p.server.running.is_none() && p.device.running.is_none());
    }
}
