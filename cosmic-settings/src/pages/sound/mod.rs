// Copyright 2023 System76 <info@system76.com>
// SPDX-License-Identifier: GPL-3.0-only

pub mod applications;
pub mod device_profiles;
/// WMDE: listening to the inputs.
pub mod listening;

use cosmic::iced::{self, Alignment, Length, window};
use cosmic::widget::space::horizontal as horizontal_space;
use cosmic::widget::{self, settings};
use cosmic::{Apply, Element, Task, surface};
use cosmic_config::{Config, ConfigGet, ConfigSet};
use cosmic_settings_audio_client::{
    self as audio_client, ALERT_VOLUME_DEFAULT, ALERT_VOLUME_KEY, Client, CosmicAudioProxy,
    EventSound, SoundEvent,
};
use cosmic_settings_page::{self as page, Section, section};
use cosmic_settings_sound::model;
use futures::executor::block_on;
use slotmap::SlotMap;
use std::sync::atomic::AtomicU32;
use std::sync::{Arc, atomic};
use std::time::Duration;

const AUDIO_CONFIG: &str = "fun.wmde.Audio";
const AMPLIFICATION_SINK: &str = "amplification_sink";
const AMPLIFICATION_SOURCE: &str = "amplification_source";

/// WMDE: the events with a sound of their own, in the order of the alerts section.
const SOUND_EVENTS: [SoundEvent; 2] = [SoundEvent::VolumeChange, SoundEvent::Notification];

#[derive(Clone, Debug)]
pub enum Message {
    /// Updates for the model.
    Model(cosmic_settings_sound::Message),
    /// Reattach the client
    ReattachClient(Arc<Client>),
    /// Change the default output.
    SetDefaultSink(usize),
    /// Change the default input output.
    SetDefaultSource(usize),
    /// Change the balance of the active sink.
    SetSinkBalance(f32),
    /// Request to change the default output volume.
    SetSinkVolume(u32),
    /// Request to change the input volume.
    SetSourceVolume(u32),
    /// Surface Action
    Surface(surface::Action<crate::app::Message>),
    /// Toggle the mute status of the output.
    ToggleSinkMute,
    /// Toggle the mute status of the input output.
    ToggleSourceMute,
    /// Toggle amplification for sink
    ToggleOverAmplificationSink(bool),
    /// Toggle amplification for sink
    ToggleOverAmplificationSource(bool),
    /// WMDE: the event sound volume slider moved.
    SetAlertVolume(u32),
    /// WMDE: the event sound volume slider was let go; the volume change sound plays.
    AlertVolumeReleased,
    /// WMDE: an event sound switched on or off.
    ToggleEventSound(SoundEvent, bool),
    /// WMDE: a sound chosen for an event, by its position in the event's list.
    SetEventSound(SoundEvent, usize),
    /// WMDE: listen to the sound chosen for an event.
    PreviewEventSound(SoundEvent),
    /// WMDE: the sounds of the sound theme, from the audio server.
    SoundNames(Vec<String>),
}

impl From<Message> for crate::pages::Message {
    fn from(message: Message) -> Self {
        crate::pages::Message::Sound(message)
    }
}

impl From<Message> for crate::Message {
    fn from(message: Message) -> Self {
        crate::Message::PageMessage(message.into())
    }
}

pub struct Page {
    entity: page::Entity,
    applications: page::Entity,
    device_profiles: page::Entity,
    listening: page::Entity,
    client: Option<audio_client::Client>,
    model: model::Model,
    sound_config: Option<Config>,
    applied_sink_volume: Arc<AtomicU32>,
    applied_sink_volume_balance: Arc<AtomicU32>,
    applied_source_volume: Arc<AtomicU32>,
    amplification_sink: bool,
    amplification_source: bool,
    /// WMDE: the event sound volume, in percent of the output volume.
    alert_volume: u32,
    /// WMDE: switch and sound of each of `SOUND_EVENTS`, in that order.
    event_sounds: [EventSound; 2],
    /// WMDE: the sounds of the sound theme to choose from.
    sound_names: Vec<String>,
}

impl Default for Page {
    fn default() -> Self {
        Self {
            entity: page::Entity::default(),
            applications: page::Entity::default(),
            device_profiles: page::Entity::default(),
            listening: page::Entity::default(),
            client: None,
            model: model::Model {
                text: model::Text {
                    hd_audio: fl!("sound-hd-audio"),
                    usb_audio: fl!("sound-usb-audio"),
                },
                ..model::Model::default()
            },
            sound_config: None,
            applied_sink_volume: Arc::new(AtomicU32::new(0)),
            applied_sink_volume_balance: Arc::new(AtomicU32::new(0)),
            applied_source_volume: Arc::new(AtomicU32::new(0)),
            amplification_sink: false,
            amplification_source: false,
            alert_volume: ALERT_VOLUME_DEFAULT,
            event_sounds: SOUND_EVENTS.map(SoundEvent::default_sound),
            sound_names: Vec::new(),
        }
    }
}

impl page::Page<crate::pages::Message> for Page {
    fn on_enter(&mut self) -> cosmic::Task<crate::pages::Message> {
        match Config::new(AUDIO_CONFIG, 1) {
            Ok(config) => {
                self.amplification_sink = config.get::<bool>(AMPLIFICATION_SINK).unwrap_or(true);
                self.amplification_source =
                    config.get::<bool>(AMPLIFICATION_SOURCE).unwrap_or(false);
                // WMDE: event sounds; without a key the audio server's default holds.
                self.alert_volume = config
                    .get::<u32>(ALERT_VOLUME_KEY)
                    .unwrap_or(ALERT_VOLUME_DEFAULT)
                    .min(100);
                self.event_sounds = SOUND_EVENTS.map(|event| {
                    config
                        .get::<EventSound>(event.config_key())
                        .unwrap_or_else(|_| event.default_sound())
                });
                self.sound_config = Some(config);
            }
            Err(why) => {
                tracing::error!(?why, "Failed to load sound config");
                self.amplification_sink = true;
                self.amplification_source = false;
            }
        }

        // WMDE: the list of sounds comes from the audio server, which knows the theme.
        cosmic::Task::future(async {
            let names = match audio_client::connect().await {
                Ok(mut client) => match client.conn.sound_names().await {
                    Ok(Ok(sounds)) => sounds.names,
                    Ok(Err(why)) => {
                        tracing::error!(?why, "audio server refused the sound names");
                        Vec::new()
                    }
                    Err(why) => {
                        tracing::error!(?why, "failed to ask for the sound names");
                        Vec::new()
                    }
                },
                Err(why) => {
                    tracing::error!(?why, "failed to connect to the audio server");
                    Vec::new()
                }
            };
            Message::SoundNames(names).into()
        })
    }

    fn content(
        &self,
        sections: &mut SlotMap<section::Entity, Section<crate::pages::Message>>,
    ) -> Option<page::Content> {
        Some(vec![
            sections.insert(output()),
            sections.insert(input()),
            sections.insert(alerts()),
            sections.insert(applications()),
            sections.insert(listening()),
            sections.insert(device_profiles()),
        ])
    }

    fn info(&self) -> page::Info {
        page::Info::new("sound", "preferences-sound-symbolic")
            .title(fl!("sound"))
            .description(fl!("xdg-entry-sound-comment"))
    }

    fn set_id(&mut self, entity: page::Entity) {
        self.entity = entity;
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

    fn on_leave(&mut self) -> Task<crate::pages::Message> {
        *self = Page {
            entity: self.entity,
            applications: self.applications,
            device_profiles: self.device_profiles,
            listening: self.listening,
            ..Page::default()
        };

        Task::none()
    }
}

impl page::AutoBind<crate::pages::Message> for Page {
    fn sub_pages(
        mut page: page::Insert<crate::pages::Message>,
    ) -> page::Insert<crate::pages::Message> {
        let id = page.sub_page_with_id::<device_profiles::Page>();
        let applications_id = page.sub_page_with_id::<applications::Page>();
        let listening_id = page.sub_page_with_id::<listening::Page>();
        let model = page.model.page_mut::<Page>().unwrap();
        model.device_profiles = id;
        model.applications = applications_id;
        model.listening = listening_id;
        page
    }
}

impl Page {
    pub fn update(&mut self, message: Message) -> Task<crate::app::Message> {
        tracing::debug!(target: "sound", ?message, "update");
        match message {
            Message::Surface(a) => return cosmic::task::message(crate::app::Message::Surface(a)),

            Message::Model(cosmic_settings_sound::Message::Subscription(message)) => {
                self.model.update(message);
            }

            Message::Model(cosmic_settings_sound::Message::Client(client)) => {
                if let Some(client) = Arc::into_inner(client) {
                    self.client = Some(client);
                    self.model = model::Model {
                        text: model::Text {
                            hd_audio: fl!("sound-hd-audio"),
                            usb_audio: fl!("sound-usb-audio"),
                        },
                        ..model::Model::default()
                    };
                }
            }

            Message::ReattachClient(client) => {
                if let Some(client) = Arc::into_inner(client) {
                    self.client = Some(client);
                }
            }

            Message::SetDefaultSink(pos) => {
                if let Some(&pos) = self.model.sinks.sorted_index.get(pos)
                    && let Some(&node_id) = self.model.sinks.id.get(pos as usize)
                    && let Some(client) = self.client.as_mut()
                {
                    block_on(async {
                        _ = client.conn.set_default(node_id, true).await;
                    });
                }
            }

            // WMDE: a jack is chosen, which is a node and a route of its card.
            Message::SetDefaultSource(pos) => {
                if let Some(input) = self.model.inputs().get(pos)
                    && let Some(client) = self.client.as_mut()
                {
                    block_on(async {
                        _ = client.conn.set_default(input.node, true).await;
                        // After the default, which may set a route of its own choice.
                        if let Some(port) = input.route {
                            _ = client
                                .conn
                                .set_route(port.device, port.card_profile_device, port.index, true)
                                .await;
                        }
                    });
                }
            }

            Message::ToggleSinkMute => {
                if let Some(ref mut client) = self.client {
                    block_on(async {
                        _ = client.conn.sink_mute_toggle().await;
                    });
                }
            }

            Message::ToggleSourceMute => {
                if let Some(ref mut client) = self.client {
                    block_on(async {
                        _ = client.conn.source_mute_toggle().await;
                    });
                }
            }

            Message::SetSinkVolume(volume) => {
                self.applied_sink_volume
                    .store(volume, atomic::Ordering::Relaxed);
                self.model.active_sink.volume = volume;
                self.model.active_sink.volume_text = volume.to_string();
                if let Some(mut client) = self.client.take() {
                    let volume = Arc::clone(&self.applied_sink_volume);
                    return cosmic::Task::future(async move {
                        tokio::time::sleep(Duration::from_millis(128)).await;
                        _ = client
                            .conn
                            .set_sink_volume(volume.load(atomic::Ordering::Relaxed))
                            .await;
                        Message::ReattachClient(Arc::new(client)).into()
                    });
                }
            }

            Message::SetSourceVolume(volume) => {
                self.applied_source_volume
                    .store(volume, atomic::Ordering::Relaxed);
                self.model.active_source.volume = volume;
                self.model.active_source.volume_text = volume.to_string();
                if let Some(mut client) = self.client.take() {
                    let volume = Arc::clone(&self.applied_source_volume);
                    return cosmic::Task::future(async move {
                        tokio::time::sleep(Duration::from_millis(128)).await;
                        _ = client
                            .conn
                            .set_source_volume(volume.load(atomic::Ordering::Relaxed))
                            .await;
                        Message::ReattachClient(Arc::new(client)).into()
                    });
                }
            }

            Message::SetSinkBalance(balance) => {
                self.applied_sink_volume_balance
                    .store((balance * 1000.0) as u32, atomic::Ordering::Relaxed);
                self.model.active_sink.balance = Some(balance);
                if let Some((mut client, sink_id)) = self.client.take().zip(self.model.default_sink)
                {
                    let balance = Arc::clone(&self.applied_sink_volume_balance);
                    return cosmic::Task::future(async move {
                        tokio::time::sleep(Duration::from_millis(128)).await;
                        _ = client
                            .conn
                            .set_node_volume_balance(
                                sink_id,
                                Some(balance.load(atomic::Ordering::Relaxed) as f32 / 1000.0),
                            )
                            .await;
                        Message::ReattachClient(Arc::new(client)).into()
                    });
                }
            }

            Message::ToggleOverAmplificationSink(enabled) => {
                self.amplification_sink = enabled;

                if let Some(config) = &self.sound_config
                    && let Err(why) = config.set(AMPLIFICATION_SINK, enabled)
                {
                    tracing::error!(?why, "Failed to save over amplification setting");
                }
            }

            Message::ToggleOverAmplificationSource(enabled) => {
                self.amplification_source = enabled;

                if let Some(config) = &self.sound_config
                    && let Err(why) = config.set(AMPLIFICATION_SOURCE, enabled)
                {
                    tracing::error!(?why, "Failed to save over amplification setting");
                }
            }

            Message::SetAlertVolume(volume) => {
                self.alert_volume = volume;
                if let Some(config) = &self.sound_config
                    && let Err(why) = config.set(ALERT_VOLUME_KEY, volume)
                {
                    tracing::error!(?why, "failed to save the event sound volume");
                }
            }

            Message::AlertVolumeReleased => {
                return preview(self.event_sound(SoundEvent::VolumeChange).sound.clone());
            }

            Message::ToggleEventSound(event, enabled) => {
                self.event_sound_mut(event).enabled = enabled;
                self.save_event_sound(event);
            }

            Message::SetEventSound(event, position) => {
                if let Some(sound) = self.sound_choices(event).into_iter().nth(position) {
                    self.event_sound_mut(event).sound = sound.clone();
                    self.save_event_sound(event);
                    return preview(sound);
                }
            }

            Message::PreviewEventSound(event) => {
                return preview(self.event_sound(event).sound.clone());
            }

            Message::SoundNames(names) => {
                self.sound_names = names;
            }
        }

        Task::none()
    }
}

impl Page {
    /// WMDE: switch and sound of an event.
    fn event_sound(&self, event: SoundEvent) -> &EventSound {
        &self.event_sounds[sound_event_index(event)]
    }

    fn event_sound_mut(&mut self, event: SoundEvent) -> &mut EventSound {
        &mut self.event_sounds[sound_event_index(event)]
    }

    fn save_event_sound(&self, event: SoundEvent) {
        if let Some(config) = &self.sound_config
            && let Err(why) = config.set(event.config_key(), self.event_sound(event).clone())
        {
            tracing::error!(?why, ?event, "failed to save the event sound");
        }
    }

    /// WMDE: what the sound of an event can be: the theme's sounds, and the event's
    /// current sound when the theme lacks it, such as a file chosen by hand.
    fn sound_choices(&self, event: SoundEvent) -> Vec<String> {
        let current = &self.event_sound(event).sound;
        let mut choices = self.sound_names.clone();
        if !choices.contains(current) {
            choices.push(current.clone());
        }
        choices
    }
}

fn sound_event_index(event: SoundEvent) -> usize {
    SOUND_EVENTS
        .iter()
        .position(|&known| known == event)
        .unwrap_or_default()
}

/// WMDE: a sound name or a file as the list shows it: the file name without its extension,
/// dashes as spaces, the first letter capital. Theme names are not translated.
fn sound_label(sound: &str) -> String {
    let stem = std::path::Path::new(sound)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or(sound)
        .replace('-', " ");
    let mut chars = stem.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

/// WMDE: play a sound for listening, through a connection of its own.
fn preview(sound: String) -> Task<crate::app::Message> {
    cosmic::Task::future(async move {
        match audio_client::connect().await {
            Ok(mut client) => {
                if let Ok(Err(why)) = client.conn.preview_sound(sound).await {
                    tracing::error!(?why, "audio server refused to play the sound");
                }
            }
            Err(why) => tracing::error!(?why, "failed to connect to the audio server"),
        }
    })
    .discard()
}

/// WMDE: the alerts section: the event sound volume, and per event a switch and a sound
/// to choose and listen to.
fn alerts() -> Section<crate::pages::Message> {
    crate::slab!(descriptions {
        volume = fl!("sound-alerts", "volume");
        volume_change = fl!("sound-alerts-volume-change");
        notification = fl!("sound-alerts-notification");
        listen = fl!("sound-alerts-preview");
    });

    Section::default()
        .title(fl!("sound-alerts"))
        .descriptions(descriptions)
        .view::<Page>(move |_binder, page, section| {
            let descriptions = &section.descriptions;

            let slider = widget::slider(0..=100, page.alert_volume, |change| {
                Message::SetAlertVolume(change).into()
            })
            .on_release(Message::AlertVolumeReleased.into())
            .width(Length::Fill)
            .apply(widget::container)
            .max_width(250.);

            let volume_control = widget::row::with_capacity(3)
                .align_y(Alignment::Center)
                .push(
                    widget::text::body(page.alert_volume.to_string())
                        .width(Length::Fixed(22.0))
                        .align_x(Alignment::Center),
                )
                .push(horizontal_space().width(8.))
                .push(slider);

            let mut controls = settings::section().title(&section.title).add(
                settings::item::builder(&*descriptions[volume])
                    .flex_control(volume_control)
                    .align_items(Alignment::Center),
            );

            for (event, label) in [
                (SoundEvent::VolumeChange, volume_change),
                (SoundEvent::Notification, notification),
            ] {
                let current = page.event_sound(event);
                let choices = page.sound_choices(event);
                let selected = choices.iter().position(|name| *name == current.sound);
                let labels: Vec<String> = choices.iter().map(|name| sound_label(name)).collect();

                let sounds = widget::dropdown::popup_dropdown(
                    labels,
                    selected,
                    move |position| Message::SetEventSound(event, position),
                    window::Id::RESERVED,
                    Message::Surface,
                    crate::Message::from,
                )
                .apply(Element::from)
                .map(crate::pages::Message::from);

                let control = widget::row::with_capacity(4)
                    .align_y(Alignment::Center)
                    .spacing(8)
                    .push(sounds)
                    .push(widget::tooltip(
                        widget::button::icon(widget::icon::from_name(
                            "media-playback-start-symbolic",
                        ))
                        .on_press(Message::PreviewEventSound(event).into()),
                        widget::text::body(&*descriptions[listen]),
                        widget::tooltip::Position::Top,
                    ))
                    .push(widget::toggler(current.enabled).on_toggle(move |enabled| {
                        Message::ToggleEventSound(event, enabled).into()
                    }));

                controls = controls.add(
                    settings::item::builder(&*descriptions[label])
                        .flex_control(control)
                        .align_items(Alignment::Center),
                );
            }

            Element::from(controls)
        })
}

fn input() -> Section<crate::pages::Message> {
    crate::slab!(descriptions {
        volume = fl!("sound-input", "volume");
        device = fl!("sound-input", "device");
        _level = fl!("sound-input", "level");
        amplification = fl!("amplification");
        amplification_desc = fl!("amplification", "desc");
    });

    Section::default()
        .title(fl!("sound-input"))
        .descriptions(descriptions)
        .view::<Page>(move |_binder, page, section| {
            if page.model.sources.id.is_empty() {
                return widget::space().into();
            }

            let slider = if page.amplification_source {
                widget::slider(0..=150, page.model.active_source.volume, |change| {
                    Message::SetSourceVolume(change).into()
                })
                .breakpoints(&[100])
            } else {
                widget::slider(0..=100, page.model.active_source.volume, |change| {
                    Message::SetSourceVolume(change).into()
                })
            }
            .width(Length::Fill)
            .apply(widget::container)
            .max_width(250.);

            let volume_control = widget::row::with_capacity(4)
                .align_y(Alignment::Center)
                // WMDE: no label, and the two states of the icon share a silhouette -
                // muting the microphone deserves words.
                .push(widget::tooltip(
                    widget::button::icon(widget::icon::from_name(
                        if page.model.active_source.mute {
                            "microphone-sensitivity-muted-symbolic"
                        } else {
                            "audio-input-microphone-symbolic"
                        },
                    ))
                    .on_press(Message::ToggleSourceMute.into()),
                    widget::text::body(if page.model.active_source.mute {
                        fl!("unmute-microphone")
                    } else {
                        fl!("mute-microphone")
                    }),
                    widget::tooltip::Position::Top,
                ))
                .push(
                    widget::text::body(&page.model.active_source.volume_text)
                        .width(Length::Fixed(22.0))
                        .align_x(Alignment::Center),
                )
                .push(horizontal_space().width(8.))
                .push(slider);
            let inputs = page.model.inputs();
            let active = page.model.active_input(&inputs);
            let labels: Vec<String> = inputs.into_iter().map(|input| input.label).collect();
            let devices = widget::dropdown::popup_dropdown(
                labels,
                active,
                Message::SetDefaultSource,
                window::Id::RESERVED,
                Message::Surface,
                crate::Message::from,
            )
            .apply(Element::from)
            .map(crate::pages::Message::from);

            let mut controls = settings::section()
                .title(&section.title)
                .add(
                    settings::item::builder(&*section.descriptions[volume])
                        .flex_control(volume_control)
                        .align_items(Alignment::Center),
                )
                .add(settings::item(&*section.descriptions[device], devices));

            controls = controls.add(
                settings::item::builder(&*section.descriptions[amplification])
                    .description(&*section.descriptions[amplification_desc])
                    .toggler(page.amplification_source, |t| {
                        Message::ToggleOverAmplificationSource(t).into()
                    }),
            );

            Element::from(controls)
        })
}

fn output() -> Section<crate::pages::Message> {
    crate::slab!(descriptions {
        volume = fl!("sound-output", "volume");
        device = fl!("sound-output", "device");
        _level = fl!("sound-output", "level");
        balance = fl!("sound-output", "balance");
        left = fl!("sound-output", "left");
        right = fl!("sound-output", "right");
        amplification = fl!("amplification");
        amplification_desc = fl!("amplification", "desc");
    });

    Section::default()
        .title(fl!("sound-output"))
        .descriptions(descriptions)
        .view::<Page>(move |_binder, page, section| {
            let slider = if page.amplification_sink {
                widget::slider(0..=150, page.model.active_sink.volume, |change| {
                    Message::SetSinkVolume(change).into()
                })
                .breakpoints(&[100])
            } else {
                widget::slider(0..=100, page.model.active_sink.volume, |change| {
                    Message::SetSinkVolume(change).into()
                })
            }
            .width(Length::Fill)
            .apply(widget::container)
            .max_width(250.);

            let volume_control = widget::row::with_capacity(4)
                .align_y(Alignment::Center)
                // WMDE: the same unlabelled mute button as on the applications page; the
                // nearest words are the section heading.
                .push(widget::tooltip(
                    widget::button::icon(if page.model.active_sink.mute {
                        widget::icon::from_name("audio-volume-muted-symbolic")
                    } else {
                        widget::icon::from_name("audio-volume-high-symbolic")
                    })
                    .on_press(Message::ToggleSinkMute.into()),
                    widget::text::body(if page.model.active_sink.mute {
                        fl!("unmute")
                    } else {
                        fl!("mute")
                    }),
                    widget::tooltip::Position::Top,
                ))
                .push(
                    widget::text::body(&page.model.active_sink.volume_text)
                        .width(Length::Fixed(22.0))
                        .align_x(Alignment::Center),
                )
                .push(horizontal_space().width(8.))
                .push(slider);

            let devices = widget::dropdown::popup_dropdown(
                &page.model.sinks.sorted_display,
                page.model.sinks.active(),
                Message::SetDefaultSink,
                window::Id::RESERVED,
                Message::Surface,
                crate::Message::from,
            )
            .apply(Element::from)
            .map(crate::pages::Message::from);

            let mut controls = settings::section()
                .title(&section.title)
                .add(
                    settings::item::builder(&*section.descriptions[volume])
                        .flex_control(volume_control)
                        .align_items(Alignment::Center),
                )
                .add(settings::item(&*section.descriptions[device], devices))
                .add(settings::item(
                    &*section.descriptions[balance],
                    widget::row::with_capacity(5)
                        .align_y(Alignment::Center)
                        .push(
                            widget::column::with_capacity(2)
                                .align_x(Alignment::Center)
                                .push(
                                    widget::text::body(&*section.descriptions[left])
                                        .align_x(Alignment::Center),
                                )
                                .push(horizontal_space().width(22.)),
                        )
                        .push(horizontal_space().width(8.))
                        .push(
                            widget::slider(
                                0.0..=2.0,
                                page.model.active_sink.balance.unwrap_or(1.0),
                                |change| Message::SetSinkBalance(change).into(),
                            )
                            .step(0.01_f32)
                            .breakpoints(&[1.0]),
                        )
                        .push(horizontal_space().width(8.))
                        .push(
                            widget::column::with_capacity(2)
                                .align_x(Alignment::Center)
                                .push(
                                    widget::text::body(&*section.descriptions[right])
                                        .align_x(Alignment::Center),
                                )
                                .push(horizontal_space().width(22.0)),
                        ),
                ));

            controls = controls.add(
                settings::item::builder(&*section.descriptions[amplification])
                    .description(&*section.descriptions[amplification_desc])
                    .toggler(page.amplification_sink, |t| {
                        Message::ToggleOverAmplificationSink(t).into()
                    }),
            );

            Element::from(controls)
        })
}

/// A section for opening the device profiles sub-page.
fn device_profiles() -> Section<crate::pages::Message> {
    crate::slab!(descriptions {
        button_txt = fl!("sound-device-profiles");
    });

    Section::default()
        .descriptions(descriptions)
        .view::<Page>(move |_binder, page, section| {
            let descriptions = &section.descriptions;

            settings::section()
                .add(crate::widget::go_next_item(
                    &descriptions[button_txt],
                    crate::pages::Message::Page(page.device_profiles),
                ))
                .into()
        })
}

/// WMDE: a section for opening the sub-page of listening to the inputs.
fn listening() -> Section<crate::pages::Message> {
    crate::slab!(descriptions {
        button_txt = fl!("sound-listening");
    });

    Section::default()
        .descriptions(descriptions)
        .view::<Page>(move |_binder, page, section| {
            settings::section()
                .add(crate::widget::go_next_item(
                    &section.descriptions[button_txt],
                    crate::pages::Message::Page(page.listening),
                ))
                .into()
        })
}

/// A section for opening the application volume controls sub-page.
fn applications() -> Section<crate::pages::Message> {
    crate::slab!(descriptions {
        button_txt = fl!("sound-applications");
    });

    Section::default()
        .descriptions(descriptions)
        .view::<Page>(move |_binder, page, section| {
            settings::section()
                .add(crate::widget::go_next_item(
                    &section.descriptions[button_txt],
                    crate::pages::Message::Page(page.applications),
                ))
                .into()
        })
}
