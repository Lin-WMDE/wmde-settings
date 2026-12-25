// Copyright 2023 System76 <info@system76.com>
// SPDX-License-Identifier: GPL-3.0-only

use crate::section::{self, Section};
use crate::{Content, Info, Page};
use cosmic::app::ContextDrawer;
use cosmic::{Element, Task};
use regex::Regex;
use slotmap::{SecondaryMap, SlotMap, SparseSecondaryMap};
use std::any::{Any, TypeId};
use std::collections::HashMap;

/// All settings pages are registered and managed by the [`Binder`].
pub struct Binder<Message> {
    pub info: SlotMap<crate::Entity, Info>,
    pub page: SecondaryMap<crate::Entity, Box<dyn Page<Message>>>,
    pub typed_page_ids: HashMap<TypeId, crate::Entity>,
    pub resource: HashMap<TypeId, Box<dyn Any>>,
    pub storage: HashMap<TypeId, SecondaryMap<crate::Entity, Box<dyn Any>>>,
    pub sub_pages: SparseSecondaryMap<crate::Entity, Vec<crate::Entity>>,
    pub sections: SlotMap<section::Entity, Section<Message>>,
    pub content: SparseSecondaryMap<crate::Entity, Content>,
}

impl<Message> Default for Binder<Message> {
    #[inline]
    fn default() -> Self {
        Self {
            content: SparseSecondaryMap::new(),
            info: SlotMap::with_key(),
            page: SecondaryMap::new(),
            typed_page_ids: HashMap::new(),
            resource: HashMap::new(),
            sections: SlotMap::with_key(),
            storage: HashMap::new(),
            sub_pages: SparseSecondaryMap::new(),
        }
    }
}

impl<Message: Clone + 'static> Binder<Message> {
    /// Check if a page exists in the model.
    #[must_use]
    #[inline]
    pub fn contains_item(&self, id: crate::Entity) -> bool {
        self.info.contains_key(id)
    }

    /// Returns the content of a page, if it has any.
    #[must_use]
    #[inline]
    pub fn content(&self, page: crate::Entity) -> Option<&[section::Entity]> {
        self.content.get(page).map(Vec::as_slice)
    }

    /// Get an immutable reference to data associated with a page.
    #[must_use]
    pub fn data<Data: 'static>(&self, id: crate::Entity) -> Option<&Data> {
        self.storage
            .get(&TypeId::of::<Data>())
            .and_then(|storage| storage.get(id))
            .and_then(|data| data.downcast_ref())
    }

    /// Get a mutable reference to data associated with a page.
    pub fn data_mut<Data: 'static>(&mut self, id: crate::Entity) -> Option<&mut Data> {
        self.storage
            .get_mut(&TypeId::of::<Data>())
            .and_then(|storage| storage.get_mut(id))
            .and_then(|data| data.downcast_mut())
    }

    /// Associates data with the item.
    pub fn data_set<Data: 'static>(&mut self, id: crate::Entity, data: Data) {
        if self.contains_item(id) {
            self.storage
                .entry(TypeId::of::<Data>())
                .or_default()
                .insert(id, Box::new(data));
        }
    }

    /// Removes a specific data type from the item.
    pub fn data_remove<Data: 'static>(&mut self, id: crate::Entity) {
        self.storage
            .get_mut(&TypeId::of::<Data>())
            .and_then(|storage| storage.remove(id));
    }

    #[must_use]
    #[inline]
    pub fn find_page_by_id(&self, id: &str) -> Option<(crate::Entity, &Info)> {
        self.info.iter().find(|(_id, info)| info.id == id)
    }

    /// Registers a new page in the settings panel.
    pub fn register<P: AutoBind<Message>>(&mut self) -> crate::Insert<'_, Message> {
        let page = P::default();

        let id = self.register_page(page);

        self.typed_page_ids.insert(TypeId::of::<P>(), id);

        P::sub_pages(crate::Insert { id, model: self })
    }

    pub fn register_page<P: Page<Message>>(&mut self, mut page: P) -> crate::Entity {
        let id = self.info.insert(page.info());

        if let Some(content) = page.content(&mut self.sections) {
            self.content.insert(id, content);
        }

        page.set_id(id);

        self.page.insert(id, Box::new(page));

        id
    }

    #[must_use]
    #[inline]
    pub fn model(&self, id: crate::Entity) -> Option<&dyn Page<Message>> {
        self.page.get(id).map(AsRef::as_ref)
    }

    #[must_use]
    #[inline]
    pub fn model_mut(&mut self, id: crate::Entity) -> Option<&mut dyn Page<Message>> {
        self.page.get_mut(id).map(AsMut::as_mut)
    }

    /// Get entity ID of page by its type ID.
    #[inline]
    pub fn page_id<P: Page<Message>>(&self) -> Option<crate::Entity> {
        self.typed_page_ids.get(&TypeId::of::<P>()).copied()
    }

    /// Obtain a reference to a page by its type ID.
    #[must_use]
    #[inline]
    pub fn page<P: Page<Message>>(&self) -> Option<&P> {
        let page = self.page.get(self.page_id::<P>()?)?;
        page.downcast_ref::<P>()
    }

    /// Create a context drawer for the given page.
    #[must_use]
    #[inline]
    pub fn context_drawer(&self, id: crate::Entity) -> Option<ContextDrawer<'_, Message>> {
        let page = self.page.get(id)?;
        page.context_drawer()
    }

    /// Create a dialog for the given page.
    #[must_use]
    #[inline]
    pub fn dialog(&self, id: crate::Entity) -> Option<Element<'_, Message>> {
        let page = self.page.get(id)?;
        page.dialog()
    }

    /// WMDE: the message that cancels the open dialog of the given page.
    #[must_use]
    #[inline]
    pub fn dialog_cancel(&self, id: crate::Entity) -> Option<Message> {
        let page = self.page.get(id)?;
        page.dialog_cancel()
    }

    /// Obtain a reference to a page by its type ID.
    #[must_use]
    #[inline]
    pub fn page_mut<P: Page<Message>>(&mut self) -> Option<&mut P> {
        let page = self.page.get_mut(self.page_id::<P>()?)?;
        page.downcast_mut::<P>()
    }

    /// Returns a Task when a context drawer is closed.
    #[inline]
    pub fn on_context_drawer_close(&mut self, id: crate::Entity) -> Option<Task<Message>> {
        if let Some(page) = self.page.get_mut(id) {
            return Some(page.on_context_drawer_close());
        }
        None
    }

    /// Returns a Task when a page is left
    #[inline]
    pub fn on_leave(&mut self, id: crate::Entity) -> Option<Task<Message>> {
        if let Some(page) = self.page.get_mut(id) {
            return Some(page.on_leave());
        }
        None
    }

    /// Calls a page's load function to refresh its data.
    #[inline]
    pub fn on_enter(&mut self, id: crate::Entity) -> Task<Message> {
        if let Some(page) = self.page.get_mut(id) {
            return page.on_enter();
        }

        Task::none()
    }

    #[must_use]
    pub fn resource<Resource: 'static>(&self) -> Option<&Resource> {
        self.resource
            .get(&TypeId::of::<Resource>())
            .and_then(|resource| resource.downcast_ref())
    }

    #[must_use]
    pub fn resource_mut<Resource: 'static>(&mut self) -> Option<&mut Resource> {
        self.resource
            .get_mut(&TypeId::of::<Resource>())
            .and_then(|resource| resource.downcast_mut())
    }

    #[allow(unused_must_use)]
    pub fn resource_register<Resource: Default + 'static>(&mut self) {
        self.resource
            .entry(TypeId::of::<Resource>())
            .or_insert_with(|| Box::<Resource>::default());
    }

    /// Finds content of panels that match the search.
    pub fn search<'a>(
        &'a self,
        rule: &'a Regex,
    ) -> impl Iterator<Item = (crate::Entity, section::Entity)> + 'a {
        self.content.iter().flat_map(move |(page, sections)| {
            let named = self.is_named(page, rule);

            sections
                .iter()
                .filter(move |&id| {
                    let section = &self.sections[*id];
                    // WMDE: then the runtime text, which needs the page model.
                    (named && !section.search_ignore)
                        || section.search_matches(rule)
                        || self
                            .page
                            .get(page)
                            .is_some_and(|model| section.search_matches_model(model.as_ref(), rule))
                })
                .map(move |&id| (page, id))
        })
    }

    /// WMDE: whether the title of the page matches the search. A group has nothing of its own to
    /// show, so its title stands for the pages in it.
    fn is_named(&self, page: crate::Entity, rule: &Regex) -> bool {
        let Some(info) = self.info.get(page) else {
            return false;
        };

        let group = info
            .parent
            .filter(|&parent| self.content(parent).is_none_or(<[_]>::is_empty))
            .and_then(|parent| self.info.get(parent));

        rule.is_match(&info.title) || group.is_some_and(|group| rule.is_match(&group.title))
    }

    /// Returns the sub-pages of a page, if it has any.
    #[inline]
    pub fn sub_pages(&self, page: crate::Entity) -> Option<&[crate::Entity]> {
        self.sub_pages.get(page).map(AsRef::as_ref)
    }

    /// WMDE: forgets a page registered at runtime, along with its sections.
    ///
    /// The counterpart to [`Self::register_page`]. Only pages the user can create and
    /// destroy need this - a panel, for instance. A page registered with
    /// [`Self::register`] must not be passed here: its type stays in `typed_page_ids` and
    /// `page_id::<P>()` would hand out an entity that no longer resolves.
    ///
    /// The entity itself is not reused, so a message still carrying it after removal
    /// resolves to nothing rather than to another page.
    pub fn remove_page(&mut self, page: crate::Entity) {
        if let Some(sections) = self.content.remove(page) {
            for section in sections {
                self.sections.remove(section);
            }
        }

        if let Some(parent) = self.info.get(page).and_then(|info| info.parent)
            && let Some(siblings) = self.sub_pages.get_mut(parent)
        {
            siblings.retain(|&sibling| sibling != page);
        }

        self.sub_pages.remove(page);
        self.page.remove(page);
        self.info.remove(page);
    }
}

pub trait AutoBind<Message: Clone + 'static>: Page<Message> + Default + 'static {
    /// Attaches sub-pages to the page.
    #[allow(clippy::must_use_candidate)]
    #[inline]
    fn sub_pages(page: crate::Insert<Message>) -> crate::Insert<Message> {
        page
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A page titled after its id, with a section for each of the titles.
    struct Titled(&'static str, &'static [&'static str]);

    impl Page<()> for Titled {
        fn info(&self) -> Info {
            Info::new(self.0, "").title(self.0)
        }

        fn content(&self, sections: &mut SlotMap<section::Entity, Section<()>>) -> Option<Content> {
            (!self.1.is_empty()).then(|| {
                self.1
                    .iter()
                    .map(|&title| {
                        let section = Section::default().title(title);
                        sections.insert(if title == "Button" {
                            section.search_ignore()
                        } else {
                            section
                        })
                    })
                    .collect()
            })
        }
    }

    fn found(pages: &Binder<()>, phrase: &str) -> Vec<String> {
        pages
            .search(&Regex::new(phrase).unwrap())
            .map(|(page, section)| {
                format!(
                    "{}/{}",
                    pages.info[page].title, pages.sections[section].title
                )
            })
            .collect()
    }

    #[test]
    fn a_page_is_found_by_its_title_and_the_title_of_its_group() {
        let mut pages = Binder::default();
        let group = pages.register_page(Titled("Input devices", &[]));
        let mouse = pages.register_page(Titled("Mouse", &["Speed", "Scrolling", "Button"]));
        let pointer = pages.register_page(Titled("Pointer", &["Size"]));
        pages.info[mouse].parent = Some(group);
        pages.info[pointer].parent = Some(mouse);

        assert_eq!(found(&pages, "Mouse"), ["Mouse/Speed", "Mouse/Scrolling"]);
        assert_eq!(found(&pages, "Input"), ["Mouse/Speed", "Mouse/Scrolling"]);
        assert_eq!(found(&pages, "Speed"), ["Mouse/Speed"]);
        assert_eq!(found(&pages, "Pointer"), ["Pointer/Size"]);
        assert!(found(&pages, "Button").is_empty());
        assert!(found(&pages, "Printer").is_empty());
    }
}
