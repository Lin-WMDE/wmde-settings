// Copyright 2026 System76 <info@system76.com>
// SPDX-License-Identifier: GPL-3.0-only

use std::sync::Arc;

use cosmic_settings_audio_client::{
    self as audio_client, Availability, NodeInfo, PlaybackInfo, ProfileInfo, RouteInfo,
};
use intmap::IntMap;

pub type DeviceId = u32;
pub type NodeId = u32;

#[derive(Debug, Default)]
pub struct Model {
    #[allow(clippy::type_complexity)]
    pub device_profile_dropdowns: Vec<(DeviceId, String, Option<usize>, Vec<u32>, Vec<String>)>,
    pub device_names: IntMap<DeviceId, String>,
    pub device_profiles: IntMap<DeviceId, Vec<ProfileInfo>>,
    pub device_profiles_active: IntMap<DeviceId, ProfileInfo>,
    pub device_routes: IntMap<DeviceId, Vec<RouteInfo>>,
    /// WMDE: the routes in use on each device, at most one per node of it.
    pub active_routes: IntMap<DeviceId, Vec<RouteInfo>>,
    pub node_devices: IntMap<NodeId, Option<u32>>,
    pub playback: Vec<Playback>,
    pub sinks: Nodes,
    pub sources: Nodes,
    pub active_sink: ActiveNode,
    pub active_source: ActiveNode,
    pub default_sink: Option<NodeId>,
    pub default_source: Option<NodeId>,
}

#[derive(Clone, Debug)]
pub struct Playback {
    pub id: NodeId,
    pub info: PlaybackInfo,
    pub mute: bool,
    pub volume: u32,
    pub balance: Option<f32>,
    /// Explicitly selected output. `None` means the playback follows the default sink.
    pub sink_id: Option<NodeId>,
}

impl Playback {
    pub fn name(&self) -> &str {
        [
            self.info.application_name.as_deref(),
            self.info.application_id.as_deref(),
            self.info.media_name.as_deref(),
            Some(self.info.node_name.as_str()),
        ]
        .into_iter()
        .flatten()
        .find(|value| !value.is_empty())
        .unwrap_or_default()
    }

    pub fn description(&self) -> Option<&str> {
        self.info
            .media_name
            .as_deref()
            .filter(|description| !description.is_empty() && *description != self.name())
    }

    pub fn selected_sink(&self, default_sink: Option<NodeId>) -> Option<NodeId> {
        self.sink_id.or(default_sink)
    }
}

/// WMDE: an input to choose. The jacks of a card are routes of one node, of which one is in use
/// at a time, so a microphone and the line in are two inputs of the same node.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Input {
    pub label: String,
    pub node: NodeId,
    /// The route to set for it; `None` when no route names the node.
    pub route: Option<InputPort>,
}

/// WMDE: a route as `SetRoute` takes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InputPort {
    pub device: DeviceId,
    pub card_profile_device: u32,
    pub index: u32,
}

#[derive(Debug, Default)]
pub struct Nodes {
    active: Option<usize>,
    pub sorted_display: Vec<Arc<str>>,
    pub sorted_index: Vec<u16>,
    pub balance: Vec<Option<f32>>,
    pub card_profile_device: Vec<Option<u32>>,
    pub description: Vec<String>,
    /// WMDE: the number the label puts before the description, 1 without one.
    pub number: Vec<u32>,
    pub devices: Vec<Option<NodeId>>,
    pub display: Vec<Arc<str>>,
    pub mute: Vec<bool>,
    pub name: Vec<String>,
    pub id: Vec<NodeId>,
    pub volume: Vec<u32>,
}

impl Nodes {
    pub fn active(&self) -> Option<usize> {
        self.active.and_then(|active| {
            self.sorted_index
                .iter()
                .position(|idx| *idx as usize == active)
        })
    }

    pub fn dropdown_sort(&mut self) {
        let mut enumerated_displays = self
            .display
            .clone()
            .into_iter()
            .enumerate()
            .map(|(index, display)| (index as u16, display))
            .collect::<Vec<_>>();
        // WMDE: twins stand together, the one without a number first.
        enumerated_displays.sort_by_cached_key(|(index, display)| {
            let index = usize::from(*index);
            sort_key(display, &self.description[index], self.number[index])
        });
        let (indexes, displays): (Vec<_>, Vec<_>) = enumerated_displays.into_iter().unzip();
        self.sorted_display = displays;
        self.sorted_index = indexes;
    }

    pub fn remove(&mut self, node_id: u32) -> bool {
        let Some(pos) = self.id.iter().position(|id| node_id == *id) else {
            return false;
        };
        self.balance.remove(pos);
        self.card_profile_device.remove(pos);
        self.description.remove(pos);
        self.number.remove(pos);
        self.devices.remove(pos);
        self.display.remove(pos);
        self.mute.remove(pos);
        self.name.remove(pos);
        self.id.remove(pos);
        self.volume.remove(pos);
        self.dropdown_sort();
        match self.active {
            Some(active) if active == pos => self.active = None,
            Some(active) if active > pos => self.active = Some(active - 1),
            _ => {}
        }
        true
    }
}

#[derive(Debug, Default)]
pub struct ActiveNode {
    pub volume_text: String,
    pub volume: u32,
    pub balance: Option<f32>,
    pub mute: bool,
}

impl Model {
    pub fn update(&mut self, event: audio_client::Event) {
        tracing::info!(target: "sound", ?event, "update");
        match event {
            audio_client::Event::NodeMute(node_id, mute) => {
                if let Some(playback) = self.playback.iter_mut().find(|item| item.id == node_id) {
                    playback.mute = mute;
                } else if let Some(pos) = self.sinks.id.iter().position(|id| node_id == *id) {
                    self.sinks.mute[pos] = mute;
                    if self.sinks.active == Some(pos) {
                        self.active_sink.mute = mute;
                    }
                } else if let Some(pos) = self.sources.id.iter().position(|id| node_id == *id) {
                    self.sources.mute[pos] = mute;
                    if self.sources.active == Some(pos) {
                        self.active_source.mute = mute;
                    }
                }
            }

            audio_client::Event::NodeVolume(node_id, volume, balance) => {
                if let Some(playback) = self.playback.iter_mut().find(|item| item.id == node_id) {
                    playback.volume = volume;
                    playback.balance = balance;
                } else if let Some(pos) = self.sinks.id.iter().position(|id| node_id == *id) {
                    self.sinks.volume[pos] = volume;
                    self.sinks.balance[pos] = balance;
                    if self.default_sink.as_ref().is_some_and(|&id| id == node_id)
                        && let Some(pos) = self.sinks.active
                    {
                        self.active_sink.mute = self.sinks.mute[pos];
                        self.active_sink.balance = balance;
                        self.active_sink.volume = self.sinks.volume[pos];
                        self.active_sink.volume_text = self.active_sink.volume.to_string();
                    }
                } else if let Some(pos) = self.sources.id.iter().position(|id| node_id == *id) {
                    self.sources.volume[pos] = volume;
                    self.sources.balance[pos] = balance;
                    if self
                        .default_source
                        .as_ref()
                        .is_some_and(|&id| id == node_id)
                        && let Some(pos) = self.sources.active
                    {
                        self.active_source.mute = self.sources.mute[pos];
                        self.active_source.volume = self.sources.volume[pos];
                        self.active_source.volume_text = self.active_source.volume.to_string();
                    }
                }
            }

            audio_client::Event::DefaultSink(node_id) => {
                self.default_sink = Some(node_id);
                if let Some(pos) = self.sinks.id.iter().position(|&id| id == node_id) {
                    self.sinks.active = Some(pos);
                    self.active_sink.mute = self.sinks.mute[pos];
                    self.active_sink.balance = self.sinks.balance[pos];
                    self.active_sink.volume = self.sinks.volume[pos];
                    self.active_sink.volume_text = self.active_sink.volume.to_string();
                }
            }

            audio_client::Event::DefaultSource(node_id) => {
                self.default_source = Some(node_id);
                if let Some(pos) = self.sources.id.iter().position(|&id| id == node_id) {
                    self.sources.active = Some(pos);
                    self.active_source.mute = self.sources.mute[pos];
                    self.active_source.volume = self.sources.volume[pos];
                    self.active_source.volume_text = self.active_source.volume.to_string();
                }
            }

            audio_client::Event::Device(device_id, device) => {
                self.device_names.insert(
                    device_id,
                    self.translate(shown_label(&device.label, &device.description)),
                );
            }

            audio_client::Event::Node(node_id, node) => {
                self.node_devices.insert(node_id, node.device_id);
                if node.is_sink {
                    let pos = if let Some(pos) = self.sinks.id.iter().position(|&id| id == node_id)
                    {
                        self.sinks.description[pos] =
                            self.translate(shown_label(&node.label, &node.description));
                        self.sinks.number[pos] = twin_number(&node);
                        self.sinks.name[pos] = node.name;
                        self.sinks.card_profile_device[pos] = node.card_profile_device;
                        pos
                    } else {
                        self.sinks.display.push(Arc::default());
                        self.sinks
                            .description
                            .push(self.translate(shown_label(&node.label, &node.description)));
                        self.sinks.number.push(twin_number(&node));
                        self.sinks.id.push(node_id);
                        self.sinks.volume.push(0);
                        self.sinks.balance.push(None);
                        self.sinks.mute.push(false);
                        self.sinks.name.push(node.name);
                        self.sinks.devices.push(node.device_id);
                        self.sinks
                            .card_profile_device
                            .push(node.card_profile_device);
                        self.sinks.id.len() - 1
                    };

                    self.sinks.display[pos] = node
                        .device_id
                        .zip(node.card_profile_device)
                        .and_then(|(device_id, node_card_profile_device)| {
                            let routes = self.device_routes.get(device_id)?;
                            for route in routes {
                                if matches!(route.availability, Availability::No) || !route.is_sink
                                {
                                    continue;
                                }

                                if route.devices.contains(&node_card_profile_device) {
                                    return Some(node_name(
                                        &self.translate(&route.description),
                                        &self.sinks.description[pos],
                                    ));
                                }
                            }

                            None
                        })
                        .unwrap_or_else(|| {
                            node_name(
                                &node.device_profile_description,
                                &self.sinks.description[pos],
                            )
                        });

                    self.sinks.dropdown_sort();

                    if let Some(default_node_id) = self.default_sink
                        && default_node_id == node_id
                    {
                        self.sinks.active = Some(pos);
                        self.active_sink.mute = self.sinks.mute[pos];
                        self.active_sink.balance = self.sinks.balance[pos];
                        self.active_sink.volume = self.sinks.volume[pos];
                        self.active_sink.volume_text = self.active_sink.volume.to_string();
                    }
                } else {
                    let pos =
                        if let Some(pos) = self.sources.id.iter().position(|&id| id == node_id) {
                            self.sources.description[pos] =
                                self.translate(shown_label(&node.label, &node.description));
                            self.sources.number[pos] = twin_number(&node);
                            self.sources.name[pos] = node.name;
                            self.sources.card_profile_device[pos] = node.card_profile_device;
                            pos
                        } else {
                            self.sources
                                .description
                                .push(self.translate(shown_label(&node.label, &node.description)));
                            self.sources.display.push(Arc::default());
                            self.sources.number.push(twin_number(&node));
                            self.sources.id.push(node_id);
                            self.sources.volume.push(0);
                            self.sources.balance.push(None);
                            self.sources.mute.push(false);
                            self.sources.name.push(node.name);
                            self.sources.devices.push(node.device_id);
                            self.sources
                                .card_profile_device
                                .push(node.card_profile_device);
                            self.sources.id.len() - 1
                        };

                    // WMDE: only an input whose every route is unavailable is unplugged; one no
                    // route names is listed under the name of its profile.
                    let route = node.device_id.zip(node.card_profile_device).map(
                        |(device_id, card_profile_device)| {
                            input_route(self.device_routes.get(device_id), card_profile_device)
                        },
                    );
                    let name = match route {
                        Some(InputRoute::Unplugged) => None,
                        Some(InputRoute::Route(route)) => Some(node_name(
                            &self.translate(&route.description),
                            &self.sources.description[pos],
                        )),
                        Some(InputRoute::Unnamed) | None => Some(node_name(
                            &node.device_profile_description,
                            &self.sources.description[pos],
                        )),
                    };

                    if let Some(name) = name {
                        self.sources.display[pos] = name;
                        self.sources.dropdown_sort();
                    } else {
                        // Remove sources that are unplugged.
                        self.sources.remove(node_id);
                        return;
                    }

                    if let Some(default_node_id) = self.default_source
                        && default_node_id == node_id
                    {
                        self.sources.active = Some(pos);
                        self.active_source.mute = self.sources.mute[pos];
                        self.active_source.volume = self.sources.volume[pos];
                        self.active_source.volume_text = self.active_source.volume.to_string();
                    }
                }
            }

            audio_client::Event::Playback(node_id, info) => {
                if let Some(playback) = self.playback.iter_mut().find(|item| item.id == node_id) {
                    playback.info = info;
                } else {
                    self.playback.push(Playback {
                        id: node_id,
                        info,
                        mute: false,
                        volume: 0,
                        balance: None,
                        sink_id: None,
                    });
                }
                self.playback
                    .sort_by(|a, b| a.name().cmp(b.name()).then(a.id.cmp(&b.id)));
            }

            audio_client::Event::PlaybackTarget(playback_id, sink_id) => {
                if let Some(playback) = self
                    .playback
                    .iter_mut()
                    .find(|playback| playback.id == playback_id)
                {
                    playback.sink_id = sink_id;
                }
            }

            audio_client::Event::ActiveRoute(device_id, index, route) => {
                self.update_device_names(device_id, &route);
                // WMDE: the server sends the whole list again on a change, from index 0.
                let routes = self.active_routes.entry(device_id).or_default();
                routes.truncate(index as usize);
                routes.push(route);
            }

            audio_client::Event::Route(device_id, index, route) => {
                let routes = self.device_routes.entry(device_id).or_default();
                if routes.len() < index as usize + 1 {
                    let additional = (index as usize + 1) - routes.capacity();
                    routes.reserve_exact(additional);
                    routes.extend(std::iter::repeat_n(RouteInfo::default(), additional));
                }
                routes[index as usize] = route.clone();
                // self.update_device_names(device_id, &route);
            }

            audio_client::Event::ActiveProfile(device_id, profile) => {
                self.device_profiles_active.insert(device_id, profile);
                self.update_device_profile_dropdowns();
            }

            audio_client::Event::Profile(device_id, index, profile) => {
                let profiles = self.device_profiles.entry(device_id).or_default();
                if profiles.len() < index as usize + 1 {
                    let additional = (index as usize + 1) - profiles.capacity();
                    profiles.reserve_exact(additional);
                    profiles.extend(std::iter::repeat_n(ProfileInfo::default(), additional));
                }

                profiles[index as usize] = profile;
                self.update_device_profile_dropdowns();
            }

            audio_client::Event::RemoveNode(node_id) => {
                self.node_devices.remove(node_id);
                self.playback.retain(|item| item.id != node_id);
                for playback in &mut self.playback {
                    if playback.sink_id == Some(node_id) {
                        playback.sink_id = None;
                    }
                }

                if !self.sinks.remove(node_id) {
                    self.sources.remove(node_id);
                }
            }

            audio_client::Event::RemoveDevice(device_id) => {
                self.device_names.remove(device_id);
                self.device_profiles.remove(device_id);
                self.device_profiles_active.remove(device_id);
                self.device_routes.remove(device_id);
                self.update_device_profile_dropdowns();
            }

            _ => (),
        }
    }

    /// WMDE: the inputs to choose from, sorted by label: every jack something can be plugged
    /// into, except those known to be empty, and the nodes without jacks.
    pub fn inputs(&self) -> Vec<Input> {
        let mut inputs = Vec::new();
        for (pos, &node) in self.sources.id.iter().enumerate() {
            let port = self.sources.devices[pos].zip(self.sources.card_profile_device[pos]);
            let before = inputs.len();
            if let Some((device, card_profile_device)) = port {
                let routes = self.device_routes.get(device).into_iter().flatten();
                inputs.extend(
                    routes
                        .filter(|route| {
                            !route.is_sink
                                && route.devices.contains(&card_profile_device)
                                && !matches!(route.availability, Availability::No)
                        })
                        .map(|route| {
                            let input = Input {
                                label: node_name(
                                    &self.translate(&route.description),
                                    &self.sources.description[pos],
                                )
                                .to_string(),
                                node,
                                route: Some(InputPort {
                                    device,
                                    card_profile_device,
                                    index: route.index,
                                }),
                            };
                            (pos, input)
                        }),
                );
            }
            if inputs.len() == before {
                let input = Input {
                    label: self.sources.display[pos].to_string(),
                    node,
                    route: None,
                };
                inputs.push((pos, input));
            }
        }
        inputs.sort_by_cached_key(|(pos, input)| {
            let nodes = &self.sources;
            let key = sort_key(&input.label, &nodes.description[*pos], nodes.number[*pos]);
            (key, input.node)
        });
        inputs.into_iter().map(|(_, input)| input).collect()
    }

    /// WMDE: the position in `inputs` of the default source, on the jack it is using.
    pub fn active_input(&self, inputs: &[Input]) -> Option<usize> {
        let node = self.default_source?;
        inputs
            .iter()
            .position(|input| {
                input.node == node && input.route.is_none_or(|port| self.is_active(port))
            })
            .or_else(|| inputs.iter().position(|input| input.node == node))
    }

    fn is_active(&self, port: InputPort) -> bool {
        self.active_routes
            .get(port.device)
            .into_iter()
            .flatten()
            .any(|route| {
                !route.is_sink
                    && route.device == port.card_profile_device
                    && route.index == port.index
            })
    }

    /// WMDE: shortens a name and leaves the rest as the server gives it, so that a device has
    /// one name here and in the sound applet, which does the same.
    pub fn translate(&self, description: &str) -> String {
        description
            .replace("High Definition", "HD")
            .replace("DisplayPort", "DP")
            .replace("Controller", "")
    }

    fn update_device_names(&mut self, device_id: DeviceId, route: &RouteInfo) {
        if matches!(route.availability, Availability::No) {
            return;
        }

        let compatible_nodes = self.node_devices.iter().filter_map(|(node, &dev_id)| {
            if dev_id? == device_id {
                Some(node)
            } else {
                None
            }
        });

        if route.is_sink {
            for n_id in compatible_nodes {
                let Some(pos) = self.sinks.id.iter().position(|&node| node == n_id) else {
                    continue;
                };

                let Some(card_profile_device) = self.sinks.card_profile_device[pos] else {
                    continue;
                };

                if route.devices.contains(&card_profile_device) {
                    self.sinks.display[pos] =
                        node_name(&route.description, &self.sinks.description[pos]);
                    self.sinks.dropdown_sort();
                    break;
                }
            }
        } else {
            for n_id in compatible_nodes {
                let Some(pos) = self.sources.id.iter().position(|&node| node == n_id) else {
                    continue;
                };

                let Some(card_profile_device) = self.sources.card_profile_device[pos] else {
                    continue;
                };

                if route.devices.contains(&card_profile_device) {
                    self.sources.display[pos] =
                        node_name(&route.description, &self.sources.description[pos]);
                    self.sources.dropdown_sort();
                    break;
                }
            }
        }
    }

    fn update_device_profile_dropdowns(&mut self) {
        self.device_profile_dropdowns = self
            .device_profiles
            .iter()
            .filter_map(|(device_id, profiles)| {
                let name = self.device_names.get(device_id)?.as_str();
                let (active_profile, indexes, descriptions) = self
                    .device_profiles_active
                    .get(device_id)
                    .map(|profile| {
                        let (indexes, descriptions): (Vec<_>, Vec<_>) = profiles
                            .iter()
                            .filter(|p| {
                                p.index == profile.index
                                    || !matches!(p.availability, audio_client::Availability::No)
                            })
                            .map(|p| (p.index, p.description.clone()))
                            .collect();

                        let pos = profiles
                            .iter()
                            .filter(|p| {
                                p.index == profile.index
                                    || !matches!(p.availability, audio_client::Availability::No)
                            })
                            .enumerate()
                            .find(|(_, p)| p.index == profile.index)
                            .map(|(pos, _)| pos);

                        (pos, indexes, descriptions)
                    })
                    .unwrap_or_else(|| {
                        let (indexes, descriptions): (Vec<_>, Vec<_>) = profiles
                            .iter()
                            .filter(|p| !matches!(p.availability, audio_client::Availability::No))
                            .map(|p| (p.index, p.description.clone()))
                            .collect();

                        (None, indexes, descriptions)
                    });

                Some((
                    device_id,
                    name.to_owned(),
                    active_profile,
                    indexes,
                    descriptions,
                ))
            })
            .collect::<Vec<_>>();

        self.device_profile_dropdowns.sort_by(|a, b| a.1.cmp(&b.1));
    }
}

fn node_name(route: &str, node: &str) -> Arc<str> {
    if route.is_empty() {
        node.to_owned()
    } else {
        [route, " - ", node].concat()
    }
    .into()
}

/// WMDE: the audio server's numbered label (`2- USB Audio Device`), or the description from
/// a server that sends none.
fn shown_label<'a>(label: &'a str, description: &'a str) -> &'a str {
    if label.is_empty() { description } else { label }
}

/// WMDE: the number in the label of a twin (`2- USB Audio Device`), 1 for the first one.
fn twin_number(node: &NodeInfo) -> u32 {
    node.label
        .strip_suffix(node.description.as_str())
        .and_then(|number| number.strip_suffix("- "))
        .and_then(|number| number.parse().ok())
        .unwrap_or(1)
}

/// WMDE: a row sorts by its text without the number of a twin, then by that number.
/// `description` is the end of `display`, after the route.
fn sort_key(display: &str, description: &str, number: u32) -> (String, u32) {
    let unnumbered = display.strip_suffix(description).and_then(|route| {
        let name = description.strip_prefix(&format!("{number}- "))?;
        Some([route, name].concat())
    });
    match unnumbered {
        Some(text) if number > 1 => (text, number),
        _ => (display.to_owned(), number),
    }
}

/// WMDE: what the routes of its device say about an input.
enum InputRoute<'a> {
    /// An available route names the input: its name goes before the device's.
    Route(&'a RouteInfo),
    /// Routes name the input and none of them is available: nothing is plugged in.
    Unplugged,
    /// No route names the input: the Pro Audio profile, or a card without routes.
    Unnamed,
}

fn input_route(routes: Option<&Vec<RouteInfo>>, card_profile_device: u32) -> InputRoute<'_> {
    let mut found = InputRoute::Unnamed;
    for route in routes.into_iter().flatten() {
        if route.is_sink || !route.devices.contains(&card_profile_device) {
            continue;
        }
        if !matches!(route.availability, Availability::No) {
            return InputRoute::Route(route);
        }
        found = InputRoute::Unplugged;
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use audio_client::Event;

    const CARD: u32 = 7;

    fn node(id: u32, is_sink: bool, card_profile_device: u32) -> Event {
        Event::Node(
            id,
            NodeInfo {
                name: String::new(),
                description: "Card".into(),
                device_profile_description: "Pro".into(),
                device_id: Some(CARD),
                card_profile_device: Some(card_profile_device),
                is_sink,
                label: "2- Card".into(),
            },
        )
    }

    fn route(index: u32, devices: &[u32], is_sink: bool, availability: Availability) -> Event {
        Event::Route(
            CARD,
            index,
            RouteInfo {
                description: "Port".into(),
                devices: devices.to_vec(),
                availability,
                is_sink,
                ..RouteInfo::default()
            },
        )
    }

    fn shown(events: impl IntoIterator<Item = Event>) -> (Vec<String>, Vec<String>) {
        let mut model = Model::default();
        for event in events {
            model.update(event);
        }
        let names = |nodes: &[Arc<str>]| nodes.iter().map(|name| name.to_string()).collect();
        (
            names(&model.sinks.sorted_display),
            names(&model.sources.sorted_display),
        )
    }

    #[test]
    fn nodes_no_route_names_are_listed_by_their_profile() {
        let (sinks, sources) = shown([
            route(0, &[3], false, Availability::Yes),
            route(1, &[4], true, Availability::Yes),
            node(1, false, 0),
            node(2, true, 1),
        ]);
        assert_eq!(sources, ["Pro - 2- Card"]);
        assert_eq!(sinks, ["Pro - 2- Card"]);
    }

    #[test]
    fn a_card_without_routes_keeps_its_inputs() {
        assert_eq!(shown([node(1, false, 0)]).1, ["Pro - 2- Card"]);
    }

    #[test]
    fn an_input_is_unplugged_when_every_route_of_it_is() {
        let gone = shown([
            route(0, &[0], false, Availability::No),
            route(1, &[0], false, Availability::No),
            node(1, false, 0),
        ]);
        assert!(gone.1.is_empty());

        let one_left = shown([
            route(0, &[0], false, Availability::No),
            route(1, &[0], false, Availability::Unknown),
            node(1, false, 0),
        ]);
        assert_eq!(one_left.1, ["Port - 2- Card"]);
    }

    fn loose(id: u32, is_sink: bool, profile: &str, description: &str, label: &str) -> Event {
        Event::Node(
            id,
            NodeInfo {
                name: String::new(),
                description: description.into(),
                device_profile_description: profile.into(),
                device_id: None,
                card_profile_device: None,
                is_sink,
                label: label.into(),
            },
        )
    }

    /// The same rows as in the test of the sound applet, whose order this has to match.
    #[test]
    fn twins_stand_together_in_the_order_of_their_numbers() {
        const USB: &str = "USB Audio Device";
        for is_sink in [true, false] {
            let mut model = Model::default();
            for (id, profile, description, label) in [
                (1, "", USB, "10- USB Audio Device"),
                (2, "Analog Output", "Loopback", "2- Loopback"),
                (3, "", USB, "2- USB Audio Device"),
                (4, "", "Dock Headphones", "Dock Headphones"),
                (5, "Analog Output", "Loopback", "Loopback"),
                (6, "", USB, USB),
                (7, "Analog Output / Speaker", "Built-in Audio", ""),
            ] {
                model.update(loose(id, is_sink, profile, description, label));
            }
            let order = [
                "Analog Output - Loopback",
                "Analog Output - 2- Loopback",
                "Analog Output / Speaker - Built-in Audio",
                "Dock Headphones",
                "USB Audio Device",
                "2- USB Audio Device",
                "10- USB Audio Device",
            ];
            let nodes = if is_sink {
                &model.sinks
            } else {
                &model.sources
            };
            let rows: Vec<&str> = nodes.sorted_display.iter().map(|row| &**row).collect();
            assert_eq!(rows, order);
            if !is_sink {
                let inputs = model.inputs();
                let rows: Vec<&str> = inputs.iter().map(|input| input.label.as_str()).collect();
                assert_eq!(rows, order);
            }
        }
    }

    #[test]
    fn a_device_is_named_as_the_server_names_it() {
        let mut model = Model::default();
        for (id, name) in [(1, "USB Audio Device"), (2, "HD Audio Generic")] {
            model.update(loose(id, true, "", name, name));
            model.update(loose(id + 10, false, "", name, name));
        }
        let rows = ["HD Audio Generic", "USB Audio Device"];
        for nodes in [&model.sinks, &model.sources] {
            assert!(nodes.sorted_display.iter().map(|row| &**row).eq(rows));
        }
    }

    #[test]
    fn the_balance_is_that_of_the_default_output() {
        let mut model = Model::default();
        for (id, balance) in [(1, 0.4), (2, 1.0)] {
            model.update(loose(id, true, "", "Card", "Card"));
            model.update(Event::NodeVolume(id, 50, Some(balance)));
        }
        for (id, balance) in [(1, 0.4), (2, 1.0), (1, 0.4)] {
            model.update(Event::DefaultSink(id));
            assert_eq!(model.active_sink.balance, Some(balance));
        }

        // The default is known before its card appears, as after a reconnection.
        model.update(Event::DefaultSink(3));
        model.update(loose(3, true, "", "Card", "Card"));
        assert_eq!(model.active_sink.balance, None);
    }

    #[test]
    fn only_the_label_numbers_a_twin() {
        assert_eq!(
            sort_key("2- Channel DAC", "2- Channel DAC", 1),
            ("2- Channel DAC".to_owned(), 1)
        );
    }

    fn jack(index: u32, name: &str, availability: Availability) -> RouteInfo {
        RouteInfo {
            index,
            description: name.into(),
            devices: vec![0],
            availability,
            ..RouteInfo::default()
        }
    }

    /// A card with a microphone jack, an empty one and a line in, all of one node.
    fn card() -> Model {
        let mut model = Model::default();
        let jacks = [
            jack(5, "Mic", Availability::Unknown),
            jack(6, "Front mic", Availability::No),
            jack(7, "Line in", Availability::Yes),
        ];
        for (at, jack) in jacks.into_iter().enumerate() {
            model.update(Event::Route(CARD, at as u32, jack));
        }
        model.update(node(1, false, 0));
        model.update(Event::DefaultSource(1));
        model
    }

    #[test]
    fn every_jack_that_may_be_in_use_is_an_input() {
        let inputs = card().inputs();
        let shown: Vec<_> = inputs
            .iter()
            .map(|input| (input.label.as_str(), input.route.map(|port| port.index)))
            .collect();
        assert_eq!(
            shown,
            [("Line in - 2- Card", Some(7)), ("Mic - 2- Card", Some(5))]
        );
    }

    #[test]
    fn the_active_input_is_the_jack_in_use() {
        let mut model = card();
        let inputs = model.inputs();
        // No active route known yet: the node is right, the jack a guess.
        assert_eq!(model.active_input(&inputs), Some(0));

        model.update(Event::ActiveRoute(
            CARD,
            0,
            jack(5, "Mic", Availability::Unknown),
        ));
        assert_eq!(model.active_input(&inputs), Some(1));

        model.update(Event::ActiveRoute(
            CARD,
            0,
            jack(7, "Line in", Availability::Yes),
        ));
        assert_eq!(model.active_input(&inputs), Some(0));
    }

    #[test]
    fn a_node_without_jacks_is_one_input() {
        let mut model = Model::default();
        model.update(node(1, false, 0));
        model.update(Event::DefaultSource(1));
        let inputs = model.inputs();
        assert_eq!(inputs.len(), 1);
        assert_eq!(inputs[0].label, "Pro - 2- Card");
        assert_eq!(inputs[0].route, None);
        assert_eq!(model.active_input(&inputs), Some(0));
    }

    #[test]
    fn an_output_route_says_nothing_about_an_input() {
        let (_, sources) = shown([route(0, &[0], true, Availability::No), node(1, false, 0)]);
        assert_eq!(sources, ["Pro - 2- Card"]);
    }
}
