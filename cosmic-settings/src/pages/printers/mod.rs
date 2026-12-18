// SPDX-License-Identifier: GPL-3.0-only

//! WMDE: the Printers page - CUPS's printers, their queues and defaults, and adding new ones.
//!
//! Reading, the test page and the user's own jobs go over IPP to the local cupsd as the user
//! (`wmde_printing::cups`). Changes go through the root helper (`helper`), which runs the CUPS
//! tools. cupsd announces printer and job events on the system bus for a subscription the
//! page holds while it is open; without one the page reads again every few seconds.

mod helper;
mod labels;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use cosmic::iced::{Alignment, Length};
use cosmic::widget::{self, settings};
use cosmic::{Apply, Element, Task};
use cosmic_settings_page::{self as page, Section, section};
use futures::{FutureExt, SinkExt, StreamExt};
use slotmap::SlotMap;
use wmde_printing::admin::{self, Device};
use wmde_printing::cups::{self, Client, Driver, Job, Options, Printer};

use helper::Failure;

/// Seconds a subscription to cupsd's events lasts, and how often the page renews it.
const LEASE: i32 = 300;
const RENEW: Duration = Duration::from_secs(240);
/// How often the page reads again when cupsd announces nothing.
const POLL: Duration = Duration::from_secs(5);
/// A burst of events settles this long before the page reads.
const SETTLE: Duration = Duration::from_millis(300);
/// The drivers the driver list shows at most; the search narrows the rest.
const DRIVERS_SHOWN: usize = 100;

const NOTIFIER: &str = "org.cups.cupsd.Notifier";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Setting {
    Media,
    Sides,
    Color,
    Quality,
}

const SETTINGS: [Setting; 4] = [
    Setting::Media,
    Setting::Sides,
    Setting::Color,
    Setting::Quality,
];

impl Setting {
    /// The key of the helper's `configure`.
    fn key(self) -> &'static str {
        match self {
            Self::Media => "media",
            Self::Sides => "sides",
            Self::Color => "print-color-mode",
            Self::Quality => "print-quality",
        }
    }

    fn label(self, value: &str) -> String {
        match self {
            Self::Media => labels::media(value),
            Self::Sides => labels::sides(value),
            Self::Color => labels::color(value),
            Self::Quality => labels::quality(value),
        }
    }

    fn title(self) -> String {
        match self {
            Self::Media => fl!("printers-options", "media"),
            Self::Sides => fl!("printers-options", "sides"),
            Self::Color => fl!("printers-options", "color"),
            Self::Quality => fl!("printers-options", "quality"),
        }
    }
}

#[derive(Clone, Debug)]
pub enum Message {
    Loaded(Result<Vec<Printer>, String>),
    Refresh,
    Menu(Option<String>),
    SetDefault(String),
    TestPage(String),
    Pause(String),
    Resume(String),
    Jobs(String),
    JobsLoaded(String, Result<Vec<Job>, String>),
    CancelJob(i32),
    CancelAll,
    Configure(String),
    OptionsLoaded(String, Result<Box<Options>, String>),
    Info(String),
    Location(String),
    Pick(Setting, usize),
    SaveOptions,
    Remove(String),
    ConfirmRemove,
    Add,
    DevicesLoaded(Result<Vec<Device>, Failure>),
    Device(usize),
    ManualUri(String),
    Next,
    Back,
    Name(String),
    Everywhere(bool),
    DriverSearch(String),
    DriversLoaded(Result<Vec<Driver>, String>),
    Driver(usize),
    ConfirmAdd,
    /// An action is done; with a notice to show above the list.
    Done(Result<Option<String>, Failure>),
    CancelDialog,
    OpenComponents,
}

impl From<Message> for crate::app::Message {
    fn from(message: Message) -> Self {
        crate::pages::Message::Printers(message).into()
    }
}

impl From<Message> for crate::pages::Message {
    fn from(message: Message) -> Self {
        crate::pages::Message::Printers(message)
    }
}

/// A printer of the list with its status line, made when the list is read.
#[derive(Clone, Debug)]
struct Row {
    printer: Printer,
    status: String,
}

#[derive(Debug)]
enum Dialog {
    Jobs {
        printer: String,
        title: String,
        jobs: Option<Vec<Job>>,
    },
    Options(OptionsForm),
    Remove {
        printer: String,
        title: String,
    },
    Add(AddForm),
}

#[derive(Debug)]
struct OptionsForm {
    printer: String,
    title: String,
    loaded: Option<Options>,
    info: String,
    location: String,
    picks: Vec<Pick>,
}

/// One default of the options dialog: the values offered and the one chosen.
#[derive(Debug)]
struct Pick {
    setting: Setting,
    values: Vec<String>,
    labels: Vec<String>,
    selected: Option<usize>,
    initial: Option<usize>,
}

#[derive(Debug, Default)]
struct AddForm {
    /// `None` while the helper scans.
    devices: Option<Vec<Device>>,
    /// The device choices, then "enter an address".
    choices: Vec<String>,
    choice: Option<usize>,
    manual: String,
    /// The second step: naming and the driver.
    setup: bool,
    name: String,
    driverless: bool,
    everywhere: bool,
    drivers: Option<Vec<Driver>>,
    search: String,
    /// The drivers that match the search, by index into `drivers`.
    matches: Vec<usize>,
    match_labels: Vec<String>,
    driver: Option<usize>,
}

impl AddForm {
    fn manual_chosen(&self) -> bool {
        self.devices
            .as_ref()
            .is_some_and(|devices| self.choice == Some(devices.len()))
    }

    fn device(&self) -> Option<&Device> {
        self.devices.as_ref()?.get(self.choice?)
    }

    /// The URI of the chosen device or the one typed.
    fn uri(&self) -> Option<String> {
        if self.manual_chosen() {
            let uri = self.manual.trim();
            return admin::valid_uri(uri).then(|| uri.to_owned());
        }
        self.device().map(|device| device.uri.clone())
    }

    fn filter(&mut self) {
        let Some(drivers) = self.drivers.as_ref() else {
            return;
        };
        let words: Vec<String> = self
            .search
            .split_whitespace()
            .map(str::to_lowercase)
            .collect();
        self.matches = drivers
            .iter()
            .enumerate()
            .filter(|(_, driver)| {
                let text = driver.make_and_model.to_lowercase();
                words.iter().all(|word| text.contains(word.as_str()))
            })
            .map(|(index, _)| index)
            .take(DRIVERS_SHOWN)
            .collect();
        self.match_labels = self
            .matches
            .iter()
            .map(|index| drivers[*index].make_and_model.clone())
            .collect();
        self.driver = None;
    }

    fn model(&self) -> Option<String> {
        if self.everywhere {
            return Some("everywhere".to_owned());
        }
        let index = *self.matches.get(self.driver?)?;
        Some(self.drivers.as_ref()?.get(index)?.name.clone())
    }
}

#[derive(Debug, Default)]
pub struct Page {
    entity: page::Entity,
    /// The optional components page, where printing is installed.
    pub components: Option<page::Entity>,
    installed: bool,
    rows: Option<Vec<Row>>,
    dialog: Option<Dialog>,
    busy: bool,
    /// The last failure, shown in the open dialog or else above the list.
    error: Option<String>,
    notice: Option<String>,
    /// The printer whose menu is open.
    menu: Option<String>,
    events: Option<tokio::sync::oneshot::Sender<()>>,
    subscription: Arc<Mutex<Option<i32>>>,
}

impl page::AutoBind<crate::pages::Message> for Page {}

impl page::Page<crate::pages::Message> for Page {
    fn set_id(&mut self, entity: page::Entity) {
        self.entity = entity;
    }

    fn info(&self) -> page::Info {
        page::Info::new("printers", "printer-symbolic")
            .title(fl!("printers"))
            .description(fl!("printers", "desc"))
    }

    fn content(
        &self,
        sections: &mut SlotMap<section::Entity, Section<crate::pages::Message>>,
    ) -> Option<page::Content> {
        Some(vec![sections.insert(printers_section())])
    }

    // WMDE: a top-level page gets no `header_view`, so the title and its button go together
    // in a header of the page's own.
    fn header(&self) -> Option<Element<'_, crate::pages::Message>> {
        widget::row::with_capacity(2)
            .push(widget::text::title3(fl!("printers")).width(Length::Fill))
            .push(
                widget::button::standard(fl!("printers", "add"))
                    .on_press_maybe((self.installed && !self.busy).then_some(Message::Add)),
            )
            .align_y(Alignment::Center)
            .apply(Element::from)
            .map(crate::pages::Message::Printers)
            .apply(Some)
    }

    // WMDE: Escape and closing the dialog window cancel the dialog, as its cancel button does.
    fn dialog_cancel(&self) -> Option<crate::pages::Message> {
        self.dialog
            .as_ref()
            .map(|_| crate::pages::Message::Printers(Message::CancelDialog))
    }

    fn dialog(&self) -> Option<Element<'_, crate::pages::Message>> {
        let view = match self.dialog.as_ref()? {
            Dialog::Jobs {
                printer,
                title,
                jobs,
            } => self.jobs_dialog(printer, title, jobs.as_deref()),
            Dialog::Options(form) => self.options_dialog(form),
            Dialog::Remove { title, .. } => {
                let mut dialog = widget::dialog()
                    .title(fl!("printers-remove", printer = title.as_str()))
                    .body(fl!("printers-remove", "body"))
                    .primary_action(
                        widget::button::destructive(fl!("remove"))
                            .on_press_maybe((!self.busy).then_some(Message::ConfirmRemove)),
                    )
                    .secondary_action(
                        widget::button::standard(fl!("cancel")).on_press(Message::CancelDialog),
                    );
                if let Some(error) = self.error.as_deref() {
                    dialog = dialog.control(error_text(error));
                }
                dialog.into()
            }
            Dialog::Add(form) => self.add_dialog(form),
        };

        Some(view.map(crate::pages::Message::Printers))
    }

    fn on_enter(&mut self) -> Task<crate::pages::Message> {
        self.installed = cups::installed();
        if !self.installed {
            self.rows = Some(Vec::new());
            return Task::none();
        }

        let load = load();
        if self.events.is_some() {
            return load;
        }

        let (cancel, events) = watch(self.subscription.clone());
        self.events = Some(cancel);
        Task::batch([load, events.map(crate::pages::Message::Printers)])
    }

    fn on_leave(&mut self) -> Task<crate::pages::Message> {
        if let Some(cancel) = self.events.take() {
            _ = cancel.send(());
        }
        if let Some(id) = self.subscription.lock().ok().and_then(|mut id| id.take()) {
            // The lease would end on its own; this only ends it sooner.
            std::thread::spawn(move || {
                if let Err(why) = Client::new(&user()).unsubscribe(id) {
                    tracing::debug!(%why, "failed to end the printers subscription");
                }
            });
        }

        self.dialog = None;
        self.menu = None;
        self.error = None;
        self.notice = None;
        self.busy = false;
        Task::none()
    }
}

impl Page {
    pub fn update(&mut self, message: Message) -> Task<crate::app::Message> {
        match message {
            Message::Loaded(Ok(printers)) => {
                self.installed = true;
                self.rows = Some(
                    printers
                        .into_iter()
                        .map(|printer| Row {
                            status: labels::status(&printer),
                            printer,
                        })
                        .collect(),
                );
                if self.dialog.is_none() {
                    self.error = None;
                }
                if let Some(Dialog::Jobs { printer, .. }) = self.dialog.as_ref() {
                    return jobs(printer.clone());
                }
            }

            Message::Loaded(Err(why)) => {
                tracing::error!(why, "failed to read the printers");
                self.installed = cups::installed();
                self.error = self.installed.then(|| fl!("printers-error", "load"));
            }

            Message::Refresh => {
                if self.installed {
                    return load();
                }
            }

            Message::Menu(name) => self.menu = name,

            Message::SetDefault(name) => {
                self.menu = None;
                return self.admin(vec!["default".into(), name], None);
            }

            Message::TestPage(name) => {
                self.menu = None;
                let title = self.title_of(&name);
                let job = fl!("printers", "test-page-title");
                self.notice = None;
                return cosmic::task::future(async move {
                    let sent = tokio::task::spawn_blocking(move || {
                        Client::new(&user()).print_test_page(&name, &job)
                    })
                    .await;
                    match sent {
                        Ok(Ok(_)) => Message::Done(Ok(Some(fl!(
                            "printers",
                            "test-page-sent",
                            printer = title.as_str()
                        )))),
                        Ok(Err(why)) => {
                            tracing::error!(%why, "failed to print the test page");
                            Message::Done(Err(Failure::Failed))
                        }
                        Err(why) => {
                            tracing::error!(%why, "the test page task failed");
                            Message::Done(Err(Failure::Failed))
                        }
                    }
                });
            }

            Message::Pause(name) => {
                self.menu = None;
                return self.admin(vec!["pause".into(), name], None);
            }

            Message::Resume(name) => {
                self.menu = None;
                return self.admin(vec!["resume".into(), name], None);
            }

            Message::Jobs(name) => {
                self.menu = None;
                self.error = None;
                self.dialog = Some(Dialog::Jobs {
                    title: self.title_of(&name),
                    printer: name.clone(),
                    jobs: None,
                });
                return jobs(name);
            }

            Message::JobsLoaded(name, result) => {
                if let Some(Dialog::Jobs { printer, jobs, .. }) = self.dialog.as_mut()
                    && *printer == name
                {
                    match result {
                        Ok(list) => *jobs = Some(list),
                        Err(why) => {
                            tracing::error!(why, "failed to read the jobs");
                            self.error = Some(fl!("printers-error", "load"));
                        }
                    }
                }
            }

            Message::CancelJob(id) => {
                return cosmic::task::future(async move {
                    let own =
                        tokio::task::spawn_blocking(move || Client::new(&user()).cancel_job(id))
                            .await;
                    match own {
                        Ok(Ok(())) => Message::Done(Ok(None)),
                        // Another user's job: only an administrator cancels it.
                        Ok(Err(
                            cups::Error::Http(401 | 403) | cups::Error::Ipp(0x0401..=0x0403, _),
                        )) => Message::Done(
                            helper::run(vec!["cancel".into(), id.to_string()])
                                .await
                                .map(|_| None),
                        ),
                        Ok(Err(why)) => {
                            tracing::error!(%why, "failed to cancel a job");
                            Message::Done(Err(Failure::Failed))
                        }
                        Err(why) => {
                            tracing::error!(%why, "the cancel task failed");
                            Message::Done(Err(Failure::Failed))
                        }
                    }
                });
            }

            Message::CancelAll => {
                if let Some(Dialog::Jobs { printer, .. }) = self.dialog.as_ref() {
                    return self.admin(vec!["cancel-all".into(), printer.clone()], None);
                }
            }

            Message::Configure(name) => {
                self.menu = None;
                self.error = None;
                self.dialog = Some(Dialog::Options(OptionsForm {
                    title: self.title_of(&name),
                    printer: name.clone(),
                    loaded: None,
                    info: String::new(),
                    location: String::new(),
                    picks: Vec::new(),
                }));
                return cosmic::task::future(async move {
                    let printer = name.clone();
                    let result =
                        tokio::task::spawn_blocking(move || Client::new(&user()).options(&printer))
                            .await
                            .map_err(|why| why.to_string())
                            .and_then(|result| result.map(Box::new).map_err(|why| why.to_string()));
                    Message::OptionsLoaded(name, result)
                });
            }

            Message::OptionsLoaded(name, result) => {
                if let Some(Dialog::Options(form)) = self.dialog.as_mut()
                    && form.printer == name
                {
                    match result {
                        Ok(options) => {
                            form.info = options.info.clone();
                            form.location = options.location.clone();
                            form.picks = picks(&options);
                            form.loaded = Some(*options);
                        }
                        Err(why) => {
                            tracing::error!(why, "failed to read the printer's options");
                            self.error = Some(fl!("printers-error", "load"));
                        }
                    }
                }
            }

            Message::Info(text) => {
                if let Some(Dialog::Options(form)) = self.dialog.as_mut() {
                    form.info = text;
                }
            }

            Message::Location(text) => {
                if let Some(Dialog::Options(form)) = self.dialog.as_mut() {
                    form.location = text;
                }
            }

            Message::Pick(setting, index) => {
                if let Some(Dialog::Options(form)) = self.dialog.as_mut()
                    && let Some(pick) = form.picks.iter_mut().find(|pick| pick.setting == setting)
                {
                    pick.selected = Some(index);
                }
            }

            Message::SaveOptions => return self.save_options(),

            Message::Remove(name) => {
                self.menu = None;
                self.error = None;
                self.dialog = Some(Dialog::Remove {
                    title: self.title_of(&name),
                    printer: name,
                });
            }

            Message::ConfirmRemove => {
                if let Some(Dialog::Remove { printer, .. }) = self.dialog.as_ref() {
                    return self.admin(vec!["delete".into(), printer.clone()], None);
                }
            }

            Message::Add => {
                self.error = None;
                self.notice = None;
                self.dialog = Some(Dialog::Add(AddForm::default()));
                return cosmic::task::future(async move {
                    Message::DevicesLoaded(
                        helper::run(vec!["devices".into()])
                            .await
                            .map(|output| output.lines().filter_map(Device::from_line).collect()),
                    )
                });
            }

            Message::DevicesLoaded(result) => {
                if let Some(Dialog::Add(form)) = self.dialog.as_mut() {
                    let devices = result.unwrap_or_else(|why| {
                        match why {
                            Failure::Cancelled => {}
                            Failure::NotAuthorized => {
                                self.error = Some(fl!("printers-error", "denied"));
                            }
                            Failure::Failed => {
                                self.error = Some(fl!("printers-error", "devices"));
                            }
                        }
                        Vec::new()
                    });
                    form.choices = devices.iter().map(device_choice).collect();
                    form.choices.push(fl!("printers-add", "manual"));
                    // The first device, or entering an address when nothing was found.
                    form.choice = Some(0);
                    form.devices = Some(devices);
                }
            }

            Message::Device(index) => {
                if let Some(Dialog::Add(form)) = self.dialog.as_mut() {
                    form.choice = Some(index);
                }
            }

            Message::ManualUri(text) => {
                if let Some(Dialog::Add(form)) = self.dialog.as_mut() {
                    form.manual = text;
                }
            }

            Message::Next => {
                let Some(Dialog::Add(form)) = self.dialog.as_mut() else {
                    return Task::none();
                };
                let Some(uri) = form.uri() else {
                    return Task::none();
                };
                let title = form
                    .device()
                    .filter(|_| !form.manual_chosen())
                    .map_or_else(|| uri.clone(), |device| device.title().to_owned());
                form.name = admin::suggested_name(&title);
                form.driverless = form.device().filter(|_| !form.manual_chosen()).map_or_else(
                    || {
                        Device {
                            uri: uri.clone(),
                            ..Device::default()
                        }
                        .driverless()
                    },
                    Device::driverless,
                );
                form.everywhere = form.driverless;
                form.search = form
                    .device()
                    .filter(|_| !form.manual_chosen())
                    .and_then(|device| device.make_and_model.split_whitespace().next())
                    .unwrap_or_default()
                    .to_owned();
                form.setup = true;
                self.error = None;
                if form.drivers.is_none() {
                    return drivers();
                }
                form.filter();
            }

            Message::Back => {
                if let Some(Dialog::Add(form)) = self.dialog.as_mut() {
                    form.setup = false;
                    self.error = None;
                }
            }

            Message::Name(name) => {
                if let Some(Dialog::Add(form)) = self.dialog.as_mut() {
                    form.name = name;
                }
            }

            Message::Everywhere(on) => {
                if let Some(Dialog::Add(form)) = self.dialog.as_mut() {
                    form.everywhere = on;
                }
            }

            Message::DriverSearch(text) => {
                if let Some(Dialog::Add(form)) = self.dialog.as_mut() {
                    form.search = text;
                    form.filter();
                }
            }

            Message::DriversLoaded(result) => {
                if let Some(Dialog::Add(form)) = self.dialog.as_mut() {
                    form.drivers = Some(result.unwrap_or_else(|why| {
                        tracing::error!(why, "failed to read the drivers");
                        self.error = Some(fl!("printers-error", "drivers"));
                        Vec::new()
                    }));
                    form.filter();
                }
            }

            Message::Driver(index) => {
                if let Some(Dialog::Add(form)) = self.dialog.as_mut() {
                    form.driver = Some(index);
                }
            }

            Message::ConfirmAdd => {
                let Some(Dialog::Add(form)) = self.dialog.as_ref() else {
                    return Task::none();
                };
                if self.add_problem(form).is_some() {
                    return Task::none();
                }
                let (Some(uri), Some(model)) = (form.uri(), form.model()) else {
                    return Task::none();
                };
                let name = form.name.trim().to_owned();
                let notice = fl!("printers-add", "added", printer = name.as_str());
                return self.admin(vec!["add".into(), name, uri, model], Some(notice));
            }

            Message::Done(result) => {
                self.busy = false;
                match result {
                    Ok(notice) => {
                        if notice.is_some() {
                            self.notice = notice;
                        }
                        // The queue stays open over its own changes.
                        if !matches!(self.dialog, Some(Dialog::Jobs { .. })) {
                            self.dialog = None;
                        }
                        self.error = None;
                    }
                    Err(Failure::Cancelled) => {}
                    Err(Failure::NotAuthorized) => {
                        self.error = Some(fl!("printers-error", "denied"));
                    }
                    Err(Failure::Failed) => {
                        self.error = Some(fl!("printers-error", "action"));
                    }
                }
                return load();
            }

            Message::CancelDialog => {
                if !self.busy {
                    self.dialog = None;
                    self.error = None;
                }
            }

            Message::OpenComponents => {
                if let Some(components) = self.components {
                    return cosmic::task::message(crate::app::Message::Page(components));
                }
            }
        }

        Task::none()
    }

    /// Runs a helper command; `Done` carries `notice` when it succeeds.
    fn admin(&mut self, args: Vec<String>, notice: Option<String>) -> Task<crate::app::Message> {
        if self.busy {
            return Task::none();
        }
        self.busy = true;
        self.error = None;
        cosmic::task::future(async move { Message::Done(helper::run(args).await.map(|_| notice)) })
    }

    fn title_of(&self, name: &str) -> String {
        self.rows
            .as_ref()
            .and_then(|rows| rows.iter().find(|row| row.printer.name == name))
            .map_or_else(|| name.to_owned(), |row| row.printer.title().to_owned())
    }

    fn save_options(&mut self) -> Task<crate::app::Message> {
        let Some(Dialog::Options(form)) = self.dialog.as_ref() else {
            return Task::none();
        };
        let Some(loaded) = form.loaded.as_ref() else {
            return Task::none();
        };

        let mut args: Vec<String> = vec!["configure".into(), form.printer.clone()];
        if form.info.trim() != loaded.info {
            args.push(format!("info={}", form.info.trim()));
        }
        if form.location.trim() != loaded.location {
            args.push(format!("location={}", form.location.trim()));
        }
        for pick in &form.picks {
            if pick.selected != pick.initial
                && let Some(value) = pick.selected.and_then(|index| pick.values.get(index))
            {
                args.push(format!("{}={value}", pick.setting.key()));
            }
        }

        if args.len() == 2 {
            self.dialog = None;
            return Task::none();
        }
        if args[2..]
            .iter()
            .any(|pair| admin::configure_pair(pair).is_none())
        {
            self.error = Some(fl!("printers-error", "text"));
            return Task::none();
        }
        self.admin(args, None)
    }

    /// Why the new printer cannot be added yet; `None` when it can.
    fn add_problem(&self, form: &AddForm) -> Option<Option<String>> {
        let name = form.name.trim();
        if name.is_empty() {
            return Some(None);
        }
        if !admin::valid_printer_name(name) {
            return Some(Some(fl!("printers-error", "name-invalid")));
        }
        let taken = self.rows.as_ref().is_some_and(|rows| {
            rows.iter()
                .any(|row| row.printer.name.eq_ignore_ascii_case(name))
        });
        if taken {
            return Some(Some(fl!("printers-error", "name-taken")));
        }
        form.model().is_none().then_some(None)
    }

    fn jobs_dialog<'a>(
        &'a self,
        _printer: &'a str,
        title: &'a str,
        jobs: Option<&'a [Job]>,
    ) -> Element<'a, Message> {
        let spacing = cosmic::theme::spacing();
        let mut control = widget::column::with_capacity(3).spacing(spacing.space_s);

        match jobs {
            None => control = control.push(widget::text::body(fl!("printers", "loading"))),
            Some([]) => control = control.push(widget::text::body(fl!("printers-jobs", "empty"))),
            Some(jobs) => {
                let mut list = widget::list_column();
                for job in jobs {
                    let name = if job.name.is_empty() {
                        fl!("printers-jobs", "untitled", id = job.id)
                    } else {
                        job.name.clone()
                    };
                    let mut details = vec![labels::job_state(job)];
                    if !job.user.is_empty() {
                        details.push(job.user.clone());
                    }
                    list = list.add(
                        settings::item::builder(name)
                            .description(details.join(", "))
                            .control(
                                widget::button::text(fl!("printers-jobs", "cancel"))
                                    .on_press_maybe(
                                        (!self.busy).then_some(Message::CancelJob(job.id)),
                                    ),
                            ),
                    );
                }
                control = control.push(widget::scrollable(list).height(Length::Shrink));
            }
        }

        if let Some(error) = self.error.as_deref() {
            control = control.push(error_text(error));
        }

        let has_jobs = jobs.is_some_and(|jobs| !jobs.is_empty());
        let mut dialog = widget::dialog()
            .title(fl!("printers-jobs", printer = title))
            .control(control)
            .primary_action(
                widget::button::suggested(fl!("printers-jobs", "close"))
                    .on_press(Message::CancelDialog),
            );
        if has_jobs {
            dialog = dialog.secondary_action(
                widget::button::destructive(fl!("printers-jobs", "cancel-all"))
                    .on_press_maybe((!self.busy).then_some(Message::CancelAll)),
            );
        }
        dialog.into()
    }

    fn options_dialog<'a>(&'a self, form: &'a OptionsForm) -> Element<'a, Message> {
        let spacing = cosmic::theme::spacing();
        let mut control = widget::column::with_capacity(3).spacing(spacing.space_s);

        if form.loaded.is_some() {
            let mut list = widget::list_column()
                .add(settings::item(
                    fl!("printers-options", "name"),
                    widget::text_input("", form.info.as_str())
                        .on_input(Message::Info)
                        .width(Length::Fixed(240.0)),
                ))
                .add(settings::item(
                    fl!("printers-options", "location"),
                    widget::text_input("", form.location.as_str())
                        .on_input(Message::Location)
                        .width(Length::Fixed(240.0)),
                ));
            for pick in &form.picks {
                let setting = pick.setting;
                list = list.add(settings::item(
                    setting.title(),
                    widget::dropdown(pick.labels.as_slice(), pick.selected, move |index| {
                        Message::Pick(setting, index)
                    }),
                ));
            }
            control = control.push(list);
        } else if self.error.is_none() {
            control = control.push(widget::text::body(fl!("printers", "loading")));
        }

        if let Some(error) = self.error.as_deref() {
            control = control.push(error_text(error));
        }

        widget::dialog()
            .title(fl!("printers-options", printer = form.title.as_str()))
            .control(control)
            .primary_action(widget::button::suggested(fl!("save")).on_press_maybe(
                (form.loaded.is_some() && !self.busy).then_some(Message::SaveOptions),
            ))
            .secondary_action(
                widget::button::standard(fl!("cancel")).on_press(Message::CancelDialog),
            )
            .into()
    }

    fn add_dialog<'a>(&'a self, form: &'a AddForm) -> Element<'a, Message> {
        let spacing = cosmic::theme::spacing();
        let mut control = widget::column::with_capacity(6).spacing(spacing.space_s);
        let problem = self.add_problem(form).flatten();

        let dialog = if !form.setup {
            match form.devices.as_ref() {
                None => {
                    control = control.push(widget::text::body(fl!("printers-add", "searching")))
                }
                Some(devices) => {
                    if devices.is_empty() {
                        control = control.push(widget::text::caption(fl!("printers-add", "none")));
                    }
                    let mut list = widget::list_column().add(settings::item(
                        fl!("printers-add", "printer"),
                        widget::dropdown(form.choices.as_slice(), form.choice, Message::Device),
                    ));
                    if form.manual_chosen() {
                        list = list.add(settings::item(
                            fl!("printers-add", "uri"),
                            widget::text_input("ipp://", form.manual.as_str())
                                .on_input(Message::ManualUri)
                                .width(Length::Fixed(260.0)),
                        ));
                    }
                    control = control.push(list);
                    if form.manual_chosen() {
                        control =
                            control.push(widget::text::caption(fl!("printers-add", "uri-note")));
                    }
                }
            }
            if let Some(error) = self.error.as_deref() {
                control = control.push(error_text(error));
            }

            widget::dialog()
                .title(fl!("printers-add"))
                .control(control)
                .primary_action(
                    widget::button::suggested(fl!("printers-add", "next"))
                        .on_press_maybe(form.uri().is_some().then_some(Message::Next)),
                )
                .secondary_action(
                    widget::button::standard(fl!("cancel")).on_press(Message::CancelDialog),
                )
        } else {
            let mut list = widget::list_column().add(settings::item(
                fl!("printers-add", "name"),
                widget::text_input("", form.name.as_str())
                    .on_input(Message::Name)
                    .width(Length::Fixed(260.0)),
            ));
            if form.driverless {
                list = list.add(settings::item(
                    fl!("printers-add", "driverless"),
                    widget::toggler(form.everywhere).on_toggle(Message::Everywhere),
                ));
            }
            if !form.everywhere {
                list = list.add(settings::item(
                    fl!("printers-add", "search"),
                    widget::text_input("", form.search.as_str())
                        .on_input(Message::DriverSearch)
                        .width(Length::Fixed(260.0)),
                ));
                if form.drivers.is_some() && !form.matches.is_empty() {
                    list = list.add(settings::item(
                        fl!("printers-add", "driver"),
                        widget::dropdown(
                            form.match_labels.as_slice(),
                            form.driver,
                            Message::Driver,
                        ),
                    ));
                }
            }
            control = control.push(list);

            if form.everywhere {
                control = control.push(widget::text::caption(fl!(
                    "printers-add",
                    "driverless-note"
                )));
            } else if form.drivers.is_none() {
                control = control.push(widget::text::body(fl!("printers-add", "drivers-loading")));
            } else if form.matches.is_empty() {
                control = control.push(widget::text::caption(fl!("printers-add", "drivers-none")));
            }

            if let Some(message) = problem.as_ref().or(self.error.as_ref()) {
                control = control.push(error_text(message));
            }

            let ready = self.add_problem(form).is_none() && !self.busy;
            widget::dialog()
                .title(fl!("printers-add"))
                .control(control)
                .primary_action(
                    widget::button::suggested(fl!("printers-add", "add"))
                        .on_press_maybe(ready.then_some(Message::ConfirmAdd)),
                )
                .secondary_action(
                    widget::button::standard(fl!("printers-add", "back"))
                        .on_press_maybe((!self.busy).then_some(Message::Back)),
                )
        };

        dialog.into()
    }

    fn row_controls<'a>(&'a self, texts: &RowTexts<'a>, printer: &Printer) -> Element<'a, Message> {
        let more = widget::button::icon(widget::icon::from_name("view-more-symbolic"));
        if self.menu.as_ref() != Some(&printer.name) {
            return widget::tooltip(
                more.on_press_maybe(
                    (!self.busy).then(|| Message::Menu(Some(printer.name.clone()))),
                ),
                widget::text::body(texts.more),
                widget::tooltip::Position::Top,
            )
            .into();
        }

        let name = || printer.name.clone();
        let mut items = widget::column::with_capacity(7);
        if !printer.is_default {
            items = items.push(menu_button(Message::SetDefault(name()), texts.make_default));
        }
        items = items
            .push(menu_button(Message::TestPage(name()), texts.test_page))
            .push(menu_button(Message::Jobs(name()), texts.queue))
            .push(menu_button(Message::Configure(name()), texts.options))
            .push(if printer.stopped() {
                menu_button(Message::Resume(name()), texts.resume)
            } else {
                menu_button(Message::Pause(name()), texts.pause)
            })
            .push(menu_button(Message::Remove(name()), texts.remove));

        items
            .width(Length::Fixed(220.0))
            .apply(widget::container)
            .padding(cosmic::theme::spacing().space_xxs)
            .class(cosmic::theme::Container::Dropdown)
            .apply(|popup| {
                widget::popover(more.on_press(Message::Menu(None)))
                    .position(widget::popover::Position::Bottom)
                    .on_close(Message::Menu(None))
                    .popup(popup)
            })
            .into()
    }
}

/// Labels every row shares, prepared with the section.
struct RowTexts<'a> {
    make_default: &'a str,
    test_page: &'a str,
    queue: &'a str,
    options: &'a str,
    pause: &'a str,
    resume: &'a str,
    remove: &'a str,
    more: &'a str,
}

fn printers_section() -> Section<crate::pages::Message> {
    crate::slab!(descriptions {
        title = fl!("printers");
        none = fl!("printers", "none");
        loading = fl!("printers", "loading");
        not_installed = fl!("printers", "not-installed");
        not_installed_desc = fl!("printers", "not-installed-desc");
        components = fl!("printers", "components");
        make_default = fl!("printers", "make-default");
        test_page = fl!("printers", "test-page");
        queue = fl!("printers", "queue");
        options = fl!("printers", "options");
        pause = fl!("printers", "pause");
        resume = fl!("printers", "resume");
        remove = fl!("remove");
        more = fl!("more-options");
    });

    Section::default()
        .title(fl!("printers"))
        .descriptions(descriptions)
        .view::<Page>(move |_binder, page, section| {
            let descriptions = &section.descriptions;
            let mut list = settings::section().title(&*descriptions[title]);

            if !page.installed {
                list = list.add(
                    settings::item::builder(&*descriptions[not_installed])
                        .description(&*descriptions[not_installed_desc])
                        .control(
                            widget::button::standard(&*descriptions[components]).on_press_maybe(
                                page.components.is_some().then_some(Message::OpenComponents),
                            ),
                        ),
                );
            } else {
                match page.rows.as_ref() {
                    None => {
                        list = list.add(settings::item_row(vec![
                            widget::text::body(&*descriptions[loading]).into(),
                        ]));
                    }
                    Some(rows) if rows.is_empty() => {
                        list = list.add(settings::item_row(vec![
                            widget::text::body(&*descriptions[none]).into(),
                        ]));
                    }
                    Some(rows) => {
                        let texts = RowTexts {
                            make_default: &descriptions[make_default],
                            test_page: &descriptions[test_page],
                            queue: &descriptions[queue],
                            options: &descriptions[options],
                            pause: &descriptions[pause],
                            resume: &descriptions[resume],
                            remove: &descriptions[remove],
                            more: &descriptions[more],
                        };
                        for row in rows {
                            list = list.add(
                                settings::item::builder(row.printer.title())
                                    .description(row.status.as_str())
                                    .control(page.row_controls(&texts, &row.printer)),
                            );
                        }
                    }
                }
            }

            // An open dialog shows the failure itself.
            let page_error = page
                .dialog
                .is_none()
                .then_some(page.error.as_deref())
                .flatten();

            widget::column::with_capacity(3)
                .spacing(cosmic::theme::spacing().space_xs)
                .push_maybe(page_error.map(error_text))
                .push_maybe(page.notice.as_deref().map(widget::text::body))
                .push(list)
                .apply(Element::from)
                .map(crate::pages::Message::Printers)
        })
}

/// The login name cupsd checks against the socket's peer.
fn user() -> String {
    std::env::var("USER")
        .or_else(|_| std::env::var("LOGNAME"))
        .unwrap_or_default()
}

fn load<Y: From<Message> + Send + 'static>() -> Task<Y> {
    cosmic::task::future(async move {
        let result = tokio::task::spawn_blocking(|| Client::new(&user()).printers())
            .await
            .map_err(|why| why.to_string())
            .and_then(|result| result.map_err(|why| why.to_string()));
        Message::Loaded(result)
    })
}

fn jobs<Y: From<Message> + Send + 'static>(printer: String) -> Task<Y> {
    cosmic::task::future(async move {
        let name = printer.clone();
        let result = tokio::task::spawn_blocking(move || Client::new(&user()).jobs(&name))
            .await
            .map_err(|why| why.to_string())
            .and_then(|result| result.map_err(|why| why.to_string()));
        Message::JobsLoaded(printer, result)
    })
}

fn drivers<Y: From<Message> + Send + 'static>() -> Task<Y> {
    cosmic::task::future(async move {
        let result = tokio::task::spawn_blocking(|| Client::new(&user()).drivers())
            .await
            .map_err(|why| why.to_string())
            .and_then(|result| result.map_err(|why| why.to_string()));
        Message::DriversLoaded(result)
    })
}

/// The choices of each default the printer offers, with the current one selected.
fn picks(options: &Options) -> Vec<Pick> {
    SETTINGS
        .iter()
        .filter_map(|setting| {
            let choice = match setting {
                Setting::Media => &options.media,
                Setting::Sides => &options.sides,
                Setting::Color => &options.color,
                Setting::Quality => &options.quality,
            };
            if choice.supported.len() < 2 {
                return None;
            }
            let selected = choice
                .default
                .as_ref()
                .and_then(|default| choice.supported.iter().position(|value| value == default));
            Some(Pick {
                setting: *setting,
                labels: choice
                    .supported
                    .iter()
                    .map(|value| setting.label(value))
                    .collect(),
                values: choice.supported.clone(),
                selected,
                initial: selected,
            })
        })
        .collect()
}

/// A found device: its name and how it is reached, since one network printer comes once for
/// every way it offers.
fn device_choice(device: &Device) -> String {
    match device.class.as_str() {
        "network" => format!(
            "{} ({}, {})",
            device.title(),
            fl!("printers-add", "network"),
            device.protocol()
        ),
        "direct" => format!("{} ({})", device.title(), device.protocol()),
        _ => device.title().to_owned(),
    }
}

/// Reads the printers again whenever cupsd announces a change; holds the subscription that
/// makes cupsd announce them. Without a subscription it reads again every few seconds.
fn watch(
    subscription: Arc<Mutex<Option<i32>>>,
) -> (tokio::sync::oneshot::Sender<()>, Task<Message>) {
    crate::utils::forward_event_loop(move |mut sender| async move {
        let subscribed =
            tokio::task::spawn_blocking(|| Client::new(&user()).subscribe(LEASE)).await;
        let id = match subscribed {
            Ok(Ok(id)) => Some(id),
            Ok(Err(why)) => {
                tracing::warn!(%why, "no subscription to cupsd's events; reading every few seconds");
                None
            }
            Err(why) => {
                tracing::warn!(%why, "the subscription task failed");
                None
            }
        };
        if let Ok(mut held) = subscription.lock() {
            *held = id;
        }

        let stream = match id {
            Some(_) => signals().await,
            None => None,
        };
        let Some(mut stream) = stream else {
            loop {
                tokio::time::sleep(POLL).await;
                if sender.send(Message::Refresh).await.is_err() {
                    return;
                }
            }
        };

        let mut renew = tokio::time::interval(RENEW);
        renew.tick().await;
        loop {
            tokio::select! {
                signal = stream.next() => {
                    if signal.is_none() {
                        return;
                    }
                    tokio::time::sleep(SETTLE).await;
                    while let Some(Some(_)) = stream.next().now_or_never() {}
                    if sender.send(Message::Refresh).await.is_err() {
                        return;
                    }
                }
                _ = renew.tick() => {
                    let Some(id) = id else { continue };
                    let renewed =
                        tokio::task::spawn_blocking(move || Client::new(&user()).renew(id, LEASE)).await;
                    if !matches!(renewed, Ok(Ok(()))) {
                        tracing::warn!("failed to renew the printers subscription");
                    }
                }
            }
        }
    })
}

/// The signals cupsd's D-Bus notifier sends on the system bus.
async fn signals() -> Option<zbus::MessageStream> {
    let connection = zbus::Connection::system()
        .await
        .inspect_err(|why| tracing::warn!(%why, "no system bus for cupsd's events"))
        .ok()?;
    let rule = zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .interface(NOTIFIER)
        .build()
        .inspect_err(|why| tracing::warn!(%why, "bad match rule for cupsd's events"))
        .ok()?;
    zbus::MessageStream::for_match_rule(rule, &connection, std::num::NonZeroUsize::new(64))
        .await
        .inspect_err(|why| tracing::warn!(%why, "cannot listen to cupsd's events"))
        .ok()
}

fn menu_button(message: Message, text: &str) -> Element<'_, Message> {
    let spacing = cosmic::theme::spacing();
    widget::text::body(text)
        .align_y(Alignment::Center)
        .apply(widget::button::custom)
        .padding([spacing.space_xxxs, spacing.space_xs])
        .width(Length::Fill)
        .class(cosmic::theme::Button::MenuItem)
        .on_press(message)
        .into()
}

fn error_text<'a, M: 'a>(message: &str) -> Element<'a, M> {
    widget::text::body(message.to_owned())
        .class(cosmic::theme::Text::Color(
            cosmic::theme::active()
                .cosmic()
                .destructive_text_color()
                .into(),
        ))
        .into()
}
