// SPDX-License-Identifier: GPL-3.0-only

//! WMDE: listening to the inputs: every input with a switch that plays it on an output, and
//! the output to play it on. The audio server does it and keeps the choice.

use super::model;
use cosmic::iced::{self, futures, window};
use cosmic::{Apply, Element, surface, widget};
use cosmic_config::{Config, ConfigGet};
use cosmic_settings_audio_client::{self as audio_client, CosmicAudioProxy, LISTEN_KEY, Listen};
use cosmic_settings_page::{self as page, Section, section};
use slotmap::SlotMap;
use std::collections::BTreeMap;

#[derive(Clone, Debug)]
pub enum Message {
    /// Update for the model.
    Model(cosmic_settings_sound::Message),
    /// An input switched on or off.
    Toggle(String, bool),
    /// An output chosen for an input: its node name, or none for the default output.
    SetOutput(String, Option<String>),
    /// The audio server has answered for an input: whether it does as asked.
    Applied(String, bool),
    /// Surface Action
    Surface(surface::Action<crate::app::Message>),
}

impl From<Message> for crate::pages::Message {
    fn from(message: Message) -> Self {
        crate::pages::Message::SoundListening(message)
    }
}

impl From<Message> for crate::Message {
    fn from(message: Message) -> Self {
        crate::Message::PageMessage(message.into())
    }
}

#[derive(Default)]
pub struct Page {
    entity: page::Entity,
    model: model::Model,
    /// What is saved, by the node name of the input.
    inputs: BTreeMap<String, Listen>,
    /// The input the audio server last failed to start.
    failed: Option<String>,
}

impl page::AutoBind<crate::pages::Message> for Page {}

impl page::Page<crate::pages::Message> for Page {
    fn on_enter(&mut self) -> cosmic::Task<crate::pages::Message> {
        self.inputs = saved();
        cosmic::Task::none()
    }

    fn info(&self) -> page::Info {
        page::Info::new("sound-listening", "preferences-sound-symbolic")
            .title(fl!("sound-listening"))
    }

    fn content(
        &self,
        sections: &mut SlotMap<section::Entity, Section<crate::pages::Message>>,
    ) -> Option<page::Content> {
        Some(vec![sections.insert(view())])
    }

    fn set_id(&mut self, entity: page::Entity) {
        self.entity = entity;
    }

    fn on_leave(&mut self) -> cosmic::Task<crate::pages::Message> {
        *self = Page {
            entity: self.entity,
            ..Page::default()
        };
        cosmic::Task::none()
    }

    fn subscription(&self, _core: &cosmic::Core) -> iced::Subscription<crate::pages::Message> {
        iced::Subscription::run(|| {
            iced::stream::channel(
                1,
                move |emitter: futures::channel::mpsc::Sender<crate::pages::Message>| async move {
                    cosmic_settings_sound::subscribe(emitter, |m| Message::Model(m).into()).await
                },
            )
        })
    }
}

impl Page {
    pub fn update(&mut self, message: Message) -> cosmic::Task<crate::app::Message> {
        match message {
            Message::Model(cosmic_settings_sound::Message::Subscription(message)) => {
                self.model.update(message);
            }

            Message::Model(cosmic_settings_sound::Message::Client(_)) => {
                self.model = model::Model {
                    text: model::Text {
                        hd_audio: fl!("sound-hd-audio"),
                        usb_audio: fl!("sound-usb-audio"),
                    },
                    ..model::Model::default()
                };
            }

            Message::Toggle(input, enabled) => {
                self.inputs.entry(input.clone()).or_default().enabled = enabled;
                return self.apply(input);
            }

            Message::SetOutput(input, output) => {
                self.inputs.entry(input.clone()).or_default().output = output;
                return self.apply(input);
            }

            Message::Applied(input, done) => {
                // The audio server saves what it really does, with the names of the devices.
                self.inputs = saved();
                if !done {
                    self.failed = Some(input);
                }
            }

            Message::Surface(action) => {
                return cosmic::task::message(crate::app::Message::Surface(action));
            }
        }

        cosmic::Task::none()
    }

    /// Hands the choice for an input to the audio server.
    fn apply(&mut self, input: String) -> cosmic::Task<crate::app::Message> {
        self.failed = None;
        let listen = self.inputs.get(&input).cloned().unwrap_or_default();
        cosmic::Task::future(async move {
            let done = match audio_client::connect().await {
                Ok(mut client) => client
                    .conn
                    .set_listen(input.clone(), listen.enabled, listen.output)
                    .await
                    .map_err(|why| why.to_string())
                    .and_then(|done| done.map_err(|why| why.to_string())),
                Err(why) => Err(why.to_string()),
            };
            if let Err(why) = &done {
                tracing::error!(why, input, "failed to set listening to the input");
            }
            Message::Applied(input, done.is_ok()).into()
        })
    }

    /// Node name and shown name of each input: those there are, in the order of the Sound
    /// page, then those listened to that are not there and could not be switched off otherwise.
    fn rows(&self) -> Vec<Row> {
        let sources = &self.model.sources;
        let mut rows: Vec<Row> = sources
            .sorted_index
            .iter()
            .zip(&sources.sorted_display)
            .filter_map(|(&pos, shown)| {
                Some(Row {
                    input: sources.name.get(usize::from(pos))?.clone(),
                    shown: shown.to_string(),
                    present: true,
                })
            })
            .collect();

        for (input, listen) in &self.inputs {
            if listen.enabled && !rows.iter().any(|row| row.input == *input) {
                rows.push(Row {
                    input: input.clone(),
                    shown: self.model.translate(&listen.label),
                    present: false,
                });
            }
        }
        rows
    }

    /// The outputs to choose from, as node names and shown names, and the chosen one.
    fn outputs(&self, listen: &Listen) -> (Vec<Option<String>>, Vec<String>, usize) {
        let sinks = &self.model.sinks;
        let mut names = vec![None];
        let mut shown = vec![fl!("sound-listening", "default-output")];
        for (&pos, display) in sinks.sorted_index.iter().zip(&sinks.sorted_display) {
            if let Some(name) = sinks.name.get(usize::from(pos)) {
                names.push(Some(name.clone()));
                shown.push(display.to_string());
            }
        }

        let selected = names
            .iter()
            .position(|name| *name == listen.output)
            .unwrap_or_else(|| {
                // Chosen, but not there: silence until it is back, so say what is awaited.
                names.push(listen.output.clone());
                shown.push(fl!(
                    "sound-listening",
                    "absent",
                    device = self.model.translate(&listen.output_label)
                ));
                names.len() - 1
            });
        (names, shown, selected)
    }
}

/// An input on the page.
struct Row {
    input: String,
    shown: String,
    present: bool,
}

/// The inputs saved by the audio server.
fn saved() -> BTreeMap<String, Listen> {
    Config::new(
        audio_client::AUDIO_CONFIG,
        audio_client::AUDIO_CONFIG_VERSION,
    )
    .ok()
    .and_then(|config| config.get(LISTEN_KEY).ok())
    .unwrap_or_default()
}

fn view() -> Section<crate::pages::Message> {
    crate::slab!(descriptions {
        listen = fl!("sound-listening", "listen");
        output = fl!("sound-listening", "output");
    });

    Section::default()
        .descriptions(descriptions)
        .view::<Page>(move |_binder, page, section| {
            let descriptions = &section.descriptions;
            let rows = page.rows();
            if rows.is_empty() {
                return widget::settings::section()
                    .add(widget::text::body(fl!("sound-listening", "none")))
                    .into();
            }

            let cards = rows.into_iter().map(|row| {
                let saved = page.inputs.get(&row.input).cloned().unwrap_or_default();
                let (names, shown, selected) = page.outputs(&saved);

                let mut switch = widget::settings::item::builder(&*descriptions[listen]);
                if page.failed.as_ref() == Some(&row.input) {
                    switch = switch.description(fl!("sound-listening", "failed"));
                }
                let switch = {
                    let input = row.input.clone();
                    switch.toggler(saved.enabled, move |enabled| {
                        Message::Toggle(input.clone(), enabled).into()
                    })
                };

                let outputs = {
                    let input = row.input.clone();
                    widget::dropdown::popup_dropdown(
                        shown,
                        Some(selected),
                        move |pos| {
                            Message::SetOutput(input.clone(), names.get(pos).cloned().flatten())
                        },
                        window::Id::RESERVED,
                        Message::Surface,
                        crate::Message::from,
                    )
                    .apply(Element::from)
                    .map(crate::pages::Message::from)
                };

                let title = if row.present {
                    row.shown
                } else {
                    fl!("sound-listening", "absent", device = row.shown)
                };
                widget::settings::section()
                    .title(title)
                    .add(switch)
                    .add(widget::settings::item(&*descriptions[output], outputs))
                    .into()
            });

            widget::settings::view_column(cards.collect()).into()
        })
}
