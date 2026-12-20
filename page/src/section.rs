// Copyright 2023 System76 <info@system76.com>
// SPDX-License-Identifier: GPL-3.0-only

use derive_setters::Setters;
use regex::Regex;
use slab::Slab;

use crate::{Binder, Page};

slotmap::new_key_type! {
    /// The unique ID of a section of page.
    pub struct Entity;
}

pub type ShowWhileFn<Message> = Box<dyn for<'a> Fn(&'a dyn Page<Message>) -> bool>;

/// WMDE: text a section builds at runtime from its page model, such as device names.
pub type SearchFn<Message> = Box<dyn for<'a> Fn(&'a dyn Page<Message>) -> Vec<String>>;

pub type ViewFn<Message> = Box<
    dyn for<'a> Fn(
        &'a Binder<Message>,
        &'a dyn Page<Message>,
        &'a Section<Message>,
    ) -> cosmic::Element<'a, Message>,
>;

/// A searchable sub-component of a page.
///
/// Searches can group multiple sections together.
#[derive(Setters)]
#[must_use]
pub struct Section<Message> {
    #[setters(into)]
    pub title: String,
    #[setters(into)]
    pub descriptions: Slab<String>,
    #[setters(skip)]
    pub show_while: Option<ShowWhileFn<Message>>,
    #[setters(skip)]
    pub view_fn: ViewFn<Message>,
    #[setters(bool)]
    pub search_ignore: bool,
    /// WMDE: runtime text the search matches besides the title and the descriptions.
    #[setters(skip)]
    pub search_fn: Option<SearchFn<Message>>,
}

impl<Message: Clone + 'static> Default for Section<Message> {
    fn default() -> Self {
        Self {
            title: String::new(),
            descriptions: Slab::new(),
            show_while: None,
            view_fn: Box::new(unimplemented),
            search_ignore: false,
            search_fn: None,
        }
    }
}

impl<Message: Clone + 'static> Section<Message> {
    #[must_use]
    #[inline]
    pub fn search_matches(&self, rule: &Regex) -> bool {
        if self.search_ignore {
            return false;
        }

        if rule.is_match(self.title.as_str()) {
            return true;
        }

        for (_, description) in &self.descriptions {
            if rule.is_match(description) {
                return true;
            }
        }

        false
    }

    /// WMDE: matches the runtime text of [`Self::search_terms`] against the page model.
    #[must_use]
    pub fn search_matches_model(&self, model: &dyn Page<Message>, rule: &Regex) -> bool {
        if self.search_ignore {
            return false;
        }

        self.search_fn
            .as_ref()
            .is_some_and(|func| func(model).iter().any(|term| rule.is_match(term)))
    }

    /// WMDE: lets the search find text the section only has at runtime, which static
    /// descriptions cannot hold: what the page collected after it was registered.
    ///
    /// # Panics
    ///
    /// Will panic if the `Model` type does not match the page type.
    #[inline]
    pub fn search_terms<Model: Page<Message>>(
        mut self,
        func: impl for<'a> Fn(&'a Model) -> Vec<String> + 'static,
    ) -> Self {
        self.search_fn = Some(Box::new(move |model: &dyn Page<Message>| {
            let model = model.downcast_ref::<Model>().unwrap_or_else(|| {
                panic!(
                    "page model type mismatch: expected {}",
                    std::any::type_name::<Model>()
                )
            });

            func(model)
        }));
        self
    }

    #[inline]
    pub fn show_while<Model: Page<Message>>(
        mut self,
        func: impl for<'a> Fn(&'a Model) -> bool + 'static,
    ) -> Self {
        self.show_while = Some(Box::new(move |model: &dyn Page<Message>| {
            let model = model.downcast_ref::<Model>().unwrap_or_else(|| {
                panic!(
                    "page model type mismatch: expected {}",
                    std::any::type_name::<Model>()
                )
            });

            func(model)
        }));
        self
    }

    /// # Panics
    ///
    /// Will panic if the `Model` type does not match the page type.
    #[inline]
    pub fn view<Model: Page<Message>>(
        mut self,
        func: impl for<'a> Fn(
            &'a Binder<Message>,
            &'a Model,
            &'a Section<Message>,
        ) -> cosmic::Element<'a, Message>
        + 'static,
    ) -> Self {
        self.view_fn = Box::new(move |binder, model: &dyn Page<Message>, section| {
            let model = model.downcast_ref::<Model>().unwrap_or_else(|| {
                panic!(
                    "page model type mismatch: expected {}",
                    std::any::type_name::<Model>()
                )
            });

            func(binder, model, section)
        });
        self
    }
}

#[must_use]
#[inline]
pub fn unimplemented<'a, Message: Clone + 'static>(
    _binder: &'a Binder<Message>,
    _page: &'a dyn Page<Message>,
    _section: &'a Section<Message>,
) -> cosmic::Element<'a, Message> {
    cosmic::widget::settings::view_column(vec![cosmic::widget::settings::section().into()]).into()
}
