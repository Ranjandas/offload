use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, mpsc};
use std::time::Duration;

use adw::prelude::*;
use gtk::{gdk, gio, glib};
use offload_core::{
    CacheKey, CancelToken, CategorySummary, ExtractionPool, FileCategory, FileKind, FileTypeFilter,
    LibgphotoCamera, MediaItem, Preview, SubfolderTemplate, ThumbnailCache, available_categories,
    extract_preview, is_already_imported, narrow_item, resolve_destination_dir,
};

use crate::sidebar::format_bytes;

const THUMB_MAX_DIM: i32 = 320;
/// Cap decoded UI textures so RGBA buffers stay ~34–50 MiB worst-case (320px max dim),
/// keeping total RSS under the 150 MB target even on 1,000+ photo cards.
const MAX_TEXTURE_CACHE_ENTRIES: usize = 128;

/// Bounded LRU cache for decoded thumbnail textures (generic for headless unit testing).
struct TextureLru<V> {
    capacity: usize,
    entries: HashMap<String, V>,
    order: VecDeque<String>,
}

impl<V: Clone> TextureLru<V> {
    fn new(capacity: usize) -> Self {
        Self {
            capacity,
            entries: HashMap::with_capacity(capacity),
            order: VecDeque::with_capacity(capacity),
        }
    }

    fn get(&mut self, key: &str) -> Option<V> {
        let value = self.entries.get(key).cloned()?;
        self.touch(key);
        Some(value)
    }

    fn insert(&mut self, key: String, value: V) {
        if self.capacity == 0 {
            return;
        }
        if self.entries.contains_key(&key) {
            self.entries.insert(key.clone(), value);
            self.touch(&key);
            return;
        }
        while self.entries.len() >= self.capacity {
            if let Some(oldest) = self.order.pop_front() {
                self.entries.remove(&oldest);
            } else {
                break;
            }
        }
        self.order.push_back(key.clone());
        self.entries.insert(key, value);
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
    }

    fn touch(&mut self, key: &str) {
        if let Some(pos) = self.order.iter().position(|k| k == key) {
            self.order.remove(pos);
            self.order.push_back(key.to_string());
        }
    }
}

type TextureCache = TextureLru<gdk::Texture>;

/// Lightweight row/tile model stored in the virtualized `gio::ListStore`.
#[derive(Debug, Clone)]
pub struct MediaEntry {
    pub item: MediaItem,
    pub imported: bool,
    pub failed: bool,
}

impl MediaEntry {
    pub fn type_label(&self) -> &'static str {
        match self.item.kind {
            FileKind::RawPlusJpeg => "RAW+JPEG",
            FileKind::Raw => "RAW",
            FileKind::Jpeg => "JPEG",
            FileKind::Video => "Video",
            FileKind::Other => "Image",
        }
    }

    /// Import result to show, if there is anything to say about it.
    pub fn status_label(&self) -> Option<&'static str> {
        if self.failed {
            Some("Failed")
        } else if self.imported {
            Some("Imported")
        } else {
            None
        }
    }

    pub fn display_name(&self) -> String {
        match (&self.item.paired_jpeg, self.item.kind) {
            (Some(jpg), FileKind::RawPlusJpeg) => {
                format!("{} + {}", self.item.primary.name, jpg.name)
            }
            _ => self.item.primary.name.clone(),
        }
    }

    pub fn short_name(&self) -> &str {
        if self.item.kind == FileKind::RawPlusJpeg {
            &self.item.stem
        } else {
            &self.item.primary.name
        }
    }

    /// Short localized date. The year is left out when it is the current one.
    pub fn date_label(&self) -> Option<String> {
        let d = offload_core::DateParts::from_system_time(self.item.modified?);
        let date =
            glib::DateTime::from_local(d.year, d.month as i32, d.day as i32, 12, 0, 0.0).ok()?;
        let this_year = glib::DateTime::now_local().is_ok_and(|now| now.year() == date.year());
        let format = if this_year { "%-d %b" } else { "%-d %b %Y" };
        date.format(format).ok().map(Into::into)
    }

    /// Caption made of the parts that are known, such as "JPEG · 31 Dec".
    fn caption(parts: impl IntoIterator<Item = Option<String>>) -> String {
        parts.into_iter().flatten().collect::<Vec<_>>().join(" · ")
    }
}

/// Thumbnail with a video placeholder behind it and a check mark for selected items.
fn build_thumbnail(list_item: &gtk::ListItem, width: i32, height: i32) -> gtk::Overlay {
    let picture = gtk::Picture::builder()
        .content_fit(gtk::ContentFit::Cover)
        .can_shrink(true)
        .build();
    // The picture is an overlay so that its shape does not affect the thumbnail size.
    let frame = gtk::Box::builder()
        .width_request(width)
        .height_request(height)
        .build();
    let overlay = gtk::Overlay::builder()
        .overflow(gtk::Overflow::Hidden)
        .css_classes(["media-thumbnail"])
        .child(&frame)
        .build();
    overlay.add_overlay(&picture);

    let video_icon = gtk::Image::builder()
        .icon_name("video-x-generic-symbolic")
        .css_classes(["dim-label"])
        .visible(false)
        .build();
    overlay.add_overlay(&video_icon);

    let check = gtk::Image::builder()
        .icon_name("object-select-symbolic")
        .halign(gtk::Align::End)
        .valign(gtk::Align::Start)
        .margin_top(4)
        .margin_end(4)
        .visible(false)
        .css_classes(["selection-check"])
        .build();
    overlay.add_overlay(&check);
    list_item
        .bind_property("selected", &check, "visible")
        .sync_create()
        .build();

    overlay
}

/// The picture and video placeholder inside a thumbnail from [`build_thumbnail`].
fn thumbnail_parts(overlay: &gtk::Overlay) -> Option<(gtk::Picture, gtk::Image)> {
    let picture = overlay
        .child()?
        .next_sibling()?
        .downcast::<gtk::Picture>()
        .ok()?;
    let video_icon = picture.next_sibling()?.downcast::<gtk::Image>().ok()?;
    Some((picture, video_icon))
}

struct ThumbResult {
    item_id: String,
    generation: u64,
    jpeg_bytes: Option<Vec<u8>>,
    orientation: Option<u16>,
    is_video: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SelectionCounts {
    pub selected: usize,
    pub selected_imported: usize,
    pub shown: usize,
    pub shown_imported: usize,
}

type SelectionChangedCb = Box<dyn Fn(SelectionCounts)>;
type ActivePicture = (String, u64, gtk::Picture, CancelToken);

pub struct MediaBrowser {
    pub root: gtk::Stack,
    store: gio::ListStore,
    selection: gtk::MultiSelection,
    all_items: RefCell<Vec<MediaItem>>,
    available_types: RefCell<Vec<CategorySummary>>,
    type_filter: RefCell<FileTypeFilter>,
    failed_ids: RefCell<HashSet<String>>,
    imported_cache: RefCell<HashMap<(String, FileKind), bool>>,
    texture_cache: Rc<RefCell<TextureCache>>,
    hide_imported: Cell<bool>,
    dest_root: RefCell<PathBuf>,
    template: Cell<SubfolderTemplate>,
    device_name: RefCell<String>,
    active_camera: RefCell<Option<Arc<LibgphotoCamera>>>,
    pool: Arc<ExtractionPool>,
    camera_pool: Arc<ExtractionPool>,
    cache: Arc<ThumbnailCache>,
    cancel_token: RefCell<CancelToken>,
    generation: Cell<u64>,
    thumb_tx: mpsc::Sender<ThumbResult>,
    /// Live `GtkPicture` widgets keyed by `item_id` with per-bind cancellation tokens.
    active_pictures: Rc<RefCell<Vec<ActivePicture>>>,
    on_selection_changed: Rc<RefCell<Option<SelectionChangedCb>>>,
}

impl MediaBrowser {
    pub fn new(default_dest: PathBuf) -> Rc<Self> {
        let store = gio::ListStore::new::<glib::BoxedAnyObject>();
        let selection = gtk::MultiSelection::new(Some(store.clone()));

        let pool = Arc::new(ExtractionPool::with_default_workers());
        // Single-worker pool for USB cameras so PTP thumbnail requests stay serialized.
        let camera_pool = Arc::new(ExtractionPool::new(1));
        let cache = Arc::new(ThumbnailCache::open_default().unwrap_or_else(|_| {
            ThumbnailCache::new(
                std::env::temp_dir().join("offload-thumbnails"),
                offload_core::DEFAULT_MEMORY_CACHE_LIMIT_BYTES,
                offload_core::DEFAULT_DISK_CACHE_LIMIT_BYTES,
            )
            .expect("failed to create fallback thumbnail cache")
        }));

        let (thumb_tx, thumb_rx) = mpsc::channel::<ThumbResult>();
        let active_pictures: Rc<RefCell<Vec<ActivePicture>>> = Rc::new(RefCell::new(Vec::new()));
        let texture_cache: Rc<RefCell<TextureCache>> =
            Rc::new(RefCell::new(TextureLru::new(MAX_TEXTURE_CACHE_ENTRIES)));

        let browser = Rc::new(Self {
            root: gtk::Stack::builder()
                .vexpand(true)
                .hexpand(true)
                .transition_type(gtk::StackTransitionType::Crossfade)
                .build(),
            store,
            selection,
            all_items: RefCell::new(Vec::new()),
            available_types: RefCell::new(Vec::new()),
            type_filter: RefCell::new(FileTypeFilter::all()),
            failed_ids: RefCell::new(HashSet::new()),
            imported_cache: RefCell::new(HashMap::new()),
            texture_cache: Rc::clone(&texture_cache),
            hide_imported: Cell::new(false),
            dest_root: RefCell::new(default_dest),
            template: Cell::new(SubfolderTemplate::YearMonthDay),
            device_name: RefCell::new(String::new()),
            active_camera: RefCell::new(None),
            pool,
            camera_pool,
            cache,
            cancel_token: RefCell::new(CancelToken::new()),
            generation: Cell::new(0),
            thumb_tx,
            active_pictures: Rc::clone(&active_pictures),
            on_selection_changed: Rc::new(RefCell::new(None)),
        });

        let grid_factory = browser.build_grid_factory();
        let grid_view = gtk::GridView::builder()
            .model(&browser.selection)
            .factory(&grid_factory)
            .min_columns(2)
            .max_columns(8)
            .single_click_activate(false)
            .build();
        grid_view.add_css_class("media-grid");
        let grid_scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .hexpand(true)
            .child(&grid_view)
            .build();

        let list_factory = browser.build_list_factory();
        let list_view = gtk::ListView::builder()
            .model(&browser.selection)
            .factory(&list_factory)
            .single_click_activate(false)
            .build();
        let list_scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .hexpand(true)
            .child(&list_view)
            .build();

        browser.root.add_named(&grid_scroll, Some("grid"));
        browser.root.add_named(&list_scroll, Some("list"));
        browser.root.set_visible_child_name("grid");

        let weak = Rc::downgrade(&browser);
        browser.selection.connect_selection_changed(move |_, _, _| {
            if let Some(b) = weak.upgrade() {
                b.emit_counts();
            }
        });

        // Drain completed thumbnail extractions onto the GTK main thread.
        let weak_pics = Rc::downgrade(&active_pictures);
        let weak_tex_cache = Rc::downgrade(&texture_cache);
        let weak_browser = Rc::downgrade(&browser);
        glib::timeout_add_local(Duration::from_millis(16), move || {
            let (Some(pics), Some(b)) = (weak_pics.upgrade(), weak_browser.upgrade()) else {
                return glib::ControlFlow::Break;
            };
            let current_gen = b.generation.get();
            for _ in 0..16 {
                let Ok(res) = thumb_rx.try_recv() else {
                    break;
                };
                if res.generation != current_gen {
                    continue;
                }
                let texture = res
                    .jpeg_bytes
                    .as_deref()
                    .and_then(|bytes| decode_scaled_texture(bytes, res.orientation));

                if let (Some(tex), Some(tc)) = (&texture, weak_tex_cache.upgrade()) {
                    tc.borrow_mut().insert(res.item_id.clone(), tex.clone());
                }

                let pics_ref = pics.borrow();
                for (id, epoch, pic, _) in pics_ref.iter() {
                    if *id == res.item_id && *epoch == current_gen {
                        if let Some(tex) = &texture {
                            pic.set_paintable(Some(tex));
                        } else if res.is_video {
                            pic.set_paintable(gtk::gdk::Paintable::NONE);
                        }
                    }
                }
            }
            glib::ControlFlow::Continue
        });

        browser
    }

    pub fn set_on_selection_changed<F>(&self, cb: F)
    where
        F: Fn(SelectionCounts) + 'static,
    {
        *self.on_selection_changed.borrow_mut() = Some(Box::new(cb));
    }

    pub fn set_view_mode(&self, grid: bool) {
        self.root
            .set_visible_child_name(if grid { "grid" } else { "list" });
    }

    pub fn set_hide_imported(&self, hide: bool) {
        self.hide_imported.set(hide);
        self.rebuild_model();
    }

    pub fn hide_imported(&self) -> bool {
        self.hide_imported.get()
    }

    pub fn available_categories(&self) -> Vec<CategorySummary> {
        self.available_types.borrow().clone()
    }

    pub fn type_filter(&self) -> FileTypeFilter {
        self.type_filter.borrow().clone()
    }

    pub fn set_type_enabled(&self, category: FileCategory, enabled: bool) {
        self.type_filter.borrow_mut().set_enabled(category, enabled);
        self.selection.unselect_all();
        self.rebuild_model();
    }

    pub fn reset_filters(&self) {
        self.type_filter.borrow_mut().clear();
        self.hide_imported.set(false);
        self.selection.unselect_all();
        self.rebuild_model();
    }

    #[allow(dead_code)]
    pub fn set_destination(&self, dest_root: PathBuf, template: SubfolderTemplate) {
        *self.dest_root.borrow_mut() = dest_root;
        self.template.set(template);
        self.imported_cache.borrow_mut().clear();
        self.rebuild_model();
    }

    #[allow(dead_code)]
    pub fn set_failed_ids(&self, ids: HashSet<String>) {
        *self.failed_ids.borrow_mut() = ids;
        self.rebuild_model();
    }

    #[allow(dead_code)]
    pub fn clear_failed_ids(&self) {
        self.failed_ids.borrow_mut().clear();
        self.rebuild_model();
    }

    pub fn set_items(
        &self,
        device_name: String,
        items: Vec<MediaItem>,
        camera: Option<Arc<LibgphotoCamera>>,
    ) {
        // Immediately cancel any in-flight thumbnail extraction from previous device.
        self.cancel_token.borrow().cancel();
        self.pool.prune_cancelled();
        self.camera_pool.prune_cancelled();
        *self.cancel_token.borrow_mut() = CancelToken::new();
        self.generation.set(self.generation.get() + 1);
        self.active_pictures.borrow_mut().clear();
        self.imported_cache.borrow_mut().clear();
        self.texture_cache.borrow_mut().clear();

        *self.device_name.borrow_mut() = device_name;
        *self.active_camera.borrow_mut() = camera;
        let cats = available_categories(&items);
        self.type_filter.borrow_mut().prune_to(&cats);
        *self.available_types.borrow_mut() = cats;
        *self.all_items.borrow_mut() = items;
        self.failed_ids.borrow_mut().clear();
        self.selection.unselect_all();
        self.rebuild_model();
    }

    pub fn select_all(&self) {
        self.selection.select_all();
    }

    pub fn select_none(&self) {
        self.selection.unselect_all();
    }

    /// Whether the device has any media, ignoring the filter.
    pub fn has_items(&self) -> bool {
        !self.all_items.borrow().is_empty()
    }

    pub fn selected_count(&self) -> usize {
        self.selection.selection().size() as usize
    }

    pub fn shown_count(&self) -> usize {
        self.store.n_items() as usize
    }

    pub fn selected_imported_count(&self) -> usize {
        let mut count = 0;
        let bitset = self.selection.selection();
        let n = bitset.size();
        for i in 0..n {
            let pos = bitset.nth(i as u32);
            if let Some(obj) = self.store.item(pos)
                && let Ok(boxed) = obj.downcast::<glib::BoxedAnyObject>()
                && boxed.borrow::<MediaEntry>().imported
            {
                count += 1;
            }
        }
        count
    }

    pub fn shown_imported_count(&self) -> usize {
        let mut count = 0;
        for pos in 0..self.store.n_items() {
            if let Some(obj) = self.store.item(pos)
                && let Ok(boxed) = obj.downcast::<glib::BoxedAnyObject>()
                && boxed.borrow::<MediaEntry>().imported
            {
                count += 1;
            }
        }
        count
    }

    #[allow(dead_code)]
    pub fn selected_items(&self) -> Vec<MediaItem> {
        let mut out = Vec::new();
        let bitset = self.selection.selection();
        let n = bitset.size();
        for i in 0..n {
            let pos = bitset.nth(i as u32);
            if let Some(obj) = self.store.item(pos)
                && let Ok(boxed) = obj.downcast::<glib::BoxedAnyObject>()
            {
                let entry = boxed.borrow::<MediaEntry>();
                out.push(entry.item.clone());
            }
        }
        out
    }

    #[allow(dead_code)]
    pub fn all_shown_items(&self) -> Vec<MediaItem> {
        let mut out = Vec::new();
        for pos in 0..self.store.n_items() {
            if let Some(obj) = self.store.item(pos)
                && let Ok(boxed) = obj.downcast::<glib::BoxedAnyObject>()
            {
                let entry = boxed.borrow::<MediaEntry>();
                out.push(entry.item.clone());
            }
        }
        out
    }

    #[allow(dead_code)]
    pub fn refresh_status(&self) {
        self.imported_cache.borrow_mut().clear();
        self.rebuild_model();
    }

    pub fn clear_cache(&self) -> offload_core::Result<()> {
        self.cache.clear_cache()
    }

    pub fn set_disk_cache_limit(&self, limit_bytes: u64) {
        self.cache.set_disk_limit(limit_bytes);
    }

    pub fn cache_stats(&self) -> offload_core::CacheStats {
        self.cache.cache_stats()
    }

    pub fn cancel_pending(&self) {
        self.cancel_token.borrow().cancel();
        self.pool.prune_cancelled();
        self.camera_pool.prune_cancelled();
    }

    fn rebuild_model(&self) {
        let dest = self.dest_root.borrow().clone();
        let tmpl = self.template.get();
        let dev_name = self.device_name.borrow().clone();
        let hide = self.hide_imported.get();
        let failed = self.failed_ids.borrow().clone();
        let type_filter = self.type_filter.borrow().clone();

        let mut imported_cache = self.imported_cache.borrow_mut();
        let entries: Vec<glib::BoxedAnyObject> = self
            .all_items
            .borrow()
            .iter()
            .filter_map(|item| {
                let narrowed = narrow_item(item, &type_filter)?;
                let imported = *imported_cache
                    .entry((narrowed.id.clone(), narrowed.kind))
                    .or_insert_with(|| {
                        let target_dir = resolve_destination_dir(
                            &dest,
                            tmpl,
                            None,
                            narrowed.modified.or(narrowed.primary.modified),
                            None,
                            &dev_name,
                        );
                        is_already_imported(&narrowed, &target_dir)
                    });
                if hide && imported {
                    return None;
                }
                let is_failed = failed.contains(&narrowed.id) || failed.contains(&item.id);
                Some(glib::BoxedAnyObject::new(MediaEntry {
                    item: narrowed,
                    imported,
                    failed: is_failed,
                }))
            })
            .collect();
        drop(imported_cache);

        self.store.splice(0, self.store.n_items(), &entries);
        self.emit_counts();
    }

    fn emit_counts(&self) {
        if let Some(cb) = self.on_selection_changed.borrow().as_ref() {
            cb(SelectionCounts {
                selected: self.selected_count(),
                selected_imported: self.selected_imported_count(),
                shown: self.shown_count(),
                shown_imported: self.shown_imported_count(),
            });
        }
    }

    fn request_thumbnail(&self, entry: &MediaEntry, picture: &gtk::Picture) {
        let item_id = entry.item.id.clone();
        let epoch = self.generation.get();
        let epoch_token = self.cancel_token.borrow().clone();
        let widget_token = CancelToken::new();
        let cache = Arc::clone(&self.cache);
        let tx = self.thumb_tx.clone();
        let is_video = entry.item.kind == FileKind::Video;

        if is_video {
            picture.set_paintable(gdk::Paintable::NONE);
            return;
        }

        // Instant hit: reuse already-decoded GdkTexture for this device session so
        // scrolling back up and toggling filters never re-decodes JPEGs on the UI thread.
        if let Some(tex) = self.texture_cache.borrow_mut().get(&item_id) {
            picture.set_paintable(Some(&tex));
            return;
        }

        self.active_pictures.borrow_mut().push((
            item_id.clone(),
            epoch,
            picture.clone(),
            widget_token.clone(),
        ));

        let source_path = entry
            .item
            .paired_jpeg
            .as_ref()
            .and_then(|j| j.path.clone())
            .or_else(|| entry.item.primary.path.clone());
        let Some(path) = source_path else {
            let Some(camera) = self.active_camera.borrow().clone() else {
                return;
            };
            let target_file = entry
                .item
                .paired_jpeg
                .clone()
                .unwrap_or_else(|| entry.item.primary.clone());
            let cache_key = CacheKey::new(&target_file.id, target_file.size, target_file.modified);

            // Fast path: render already-cached in-memory thumbnails immediately without
            // queueing behind slow USB camera requests.
            if let Some(bytes) = cache.get_memory(&cache_key) {
                if let Some(tex) = decode_scaled_texture(&bytes, None) {
                    self.texture_cache
                        .borrow_mut()
                        .insert(item_id.clone(), tex.clone());
                    picture.set_paintable(Some(&tex));
                }
                return;
            }

            // Second fast path: check disk cache on the local worker pool first, and only
            // enqueue a USB camera request on a true cache miss.
            let camera_pool = Arc::clone(&self.camera_pool);
            self.pool.submit(widget_token.clone(), move || {
                if epoch_token.is_cancelled() || widget_token.is_cancelled() {
                    return;
                }
                if let Some(cached) = cache.get_disk(&cache_key) {
                    let _ = tx.send(ThumbResult {
                        item_id,
                        generation: epoch,
                        jpeg_bytes: Some(cached),
                        orientation: None,
                        is_video: false,
                    });
                    return;
                }
                let camera_token = widget_token.clone();
                camera_pool.submit(camera_token, move || {
                    if epoch_token.is_cancelled() || widget_token.is_cancelled() {
                        return;
                    }
                    if let Ok(bytes) = camera.get_thumbnail(&target_file) {
                        if !epoch_token.is_cancelled() {
                            let _ = cache.insert(&cache_key, bytes.clone());
                        }
                        if !epoch_token.is_cancelled() && !widget_token.is_cancelled() {
                            let _ = tx.send(ThumbResult {
                                item_id,
                                generation: epoch,
                                jpeg_bytes: Some(bytes),
                                orientation: None,
                                is_video: false,
                            });
                        }
                    }
                });
            });
            return;
        };

        let file_size = entry.item.primary.size;
        let mtime = entry.item.primary.modified;
        let cache_key = CacheKey::new(&path.to_string_lossy(), file_size, mtime);

        // Fast memory cache hit renders immediately without worker roundtrip.
        if let Some(bytes) = cache.get_memory(&cache_key) {
            if let Some(tex) = decode_scaled_texture(&bytes, None) {
                self.texture_cache
                    .borrow_mut()
                    .insert(item_id.clone(), tex.clone());
                picture.set_paintable(Some(&tex));
            }
            return;
        }

        // Disk cache hit check and embedded JPEG extraction happen off main thread.
        self.pool.submit(widget_token.clone(), move || {
            if epoch_token.is_cancelled() || widget_token.is_cancelled() {
                return;
            }
            if let Some(cached) = cache.get_disk(&cache_key) {
                let _ = tx.send(ThumbResult {
                    item_id,
                    generation: epoch,
                    jpeg_bytes: Some(cached),
                    orientation: None,
                    is_video: false,
                });
                return;
            }
            if let Ok(Preview::Jpeg { bytes, metadata }) = extract_preview(&path) {
                if !epoch_token.is_cancelled() {
                    let _ = cache.insert(&cache_key, bytes.clone());
                }
                if !epoch_token.is_cancelled() && !widget_token.is_cancelled() {
                    let _ = tx.send(ThumbResult {
                        item_id,
                        generation: epoch,
                        jpeg_bytes: Some(bytes),
                        orientation: metadata.orientation,
                        is_video: false,
                    });
                }
            }
        });
    }

    fn build_grid_factory(self: &Rc<Self>) -> gtk::SignalListItemFactory {
        let factory = gtk::SignalListItemFactory::new();

        factory.connect_setup(|_, obj| {
            let list_item = obj.downcast_ref::<gtk::ListItem>().unwrap();

            let card = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .spacing(4)
                .css_classes(["media-tile"])
                .build();
            card.append(&build_thumbnail(list_item, 148, 104));
            card.append(&caption_label(&["caption-heading"]));
            card.append(&caption_label(&["caption", "dim-label"]));
            list_item.set_child(Some(&card));
        });

        let this = Rc::clone(self);
        factory.connect_bind(move |_, obj| {
            let list_item = obj.downcast_ref::<gtk::ListItem>().unwrap();
            let Some(item_obj) = list_item.item() else {
                return;
            };
            let boxed = item_obj.downcast::<glib::BoxedAnyObject>().unwrap();
            let entry = boxed.borrow::<MediaEntry>().clone();

            let root = list_item.child().unwrap();
            let overlay = root
                .first_child()
                .unwrap()
                .downcast::<gtk::Overlay>()
                .unwrap();
            let (picture, video_icon) = thumbnail_parts(&overlay).unwrap();
            picture.set_paintable(gdk::Paintable::NONE);
            video_icon.set_visible(entry.item.kind == FileKind::Video);

            let name_label = next_label(&overlay);
            let meta_label = next_label(&name_label);
            name_label.set_label(entry.short_name());
            // Imported items drop the date to keep the caption on one line.
            let status = entry.status_label().map(String::from);
            let date = if status.is_some() {
                None
            } else {
                entry.date_label()
            };
            meta_label.set_label(&MediaEntry::caption([
                status,
                Some(entry.type_label().to_string()),
                date,
                Some(format_bytes(entry.item.total_size())),
            ]));

            this.request_thumbnail(&entry, &picture);
        });

        let active_pics = Rc::clone(&self.active_pictures);
        factory.connect_unbind(move |_, obj| {
            let list_item = obj.downcast_ref::<gtk::ListItem>().unwrap();
            if let Some((picture, _)) = list_item
                .child()
                .and_then(|c| c.first_child())
                .and_then(|c| c.downcast::<gtk::Overlay>().ok())
                .and_then(|o| thumbnail_parts(&o))
            {
                picture.set_paintable(gdk::Paintable::NONE);
                active_pics.borrow_mut().retain(|(_, _, p, tok)| {
                    if p == &picture {
                        tok.cancel();
                        false
                    } else {
                        true
                    }
                });
            }
        });

        factory
    }

    fn build_list_factory(self: &Rc<Self>) -> gtk::SignalListItemFactory {
        let factory = gtk::SignalListItemFactory::new();

        factory.connect_setup(|_, obj| {
            let list_item = obj.downcast_ref::<gtk::ListItem>().unwrap();
            let row = gtk::Box::builder()
                .orientation(gtk::Orientation::Horizontal)
                .spacing(12)
                .margin_start(6)
                .margin_end(6)
                .margin_top(6)
                .margin_bottom(6)
                .build();

            let text = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .spacing(2)
                .hexpand(true)
                .valign(gtk::Align::Center)
                .build();
            text.append(&caption_label(&[]));
            text.append(&caption_label(&["caption", "dim-label"]));

            let status_label = gtk::Label::builder()
                .xalign(1.0)
                .css_classes(["caption"])
                .build();
            let size_label = gtk::Label::builder()
                .width_chars(8)
                .xalign(1.0)
                .css_classes(["caption", "dim-label", "numeric"])
                .build();

            row.append(&build_thumbnail(list_item, 64, 44));
            row.append(&text);
            row.append(&status_label);
            row.append(&size_label);
            list_item.set_child(Some(&row));
        });

        let this = Rc::clone(self);
        factory.connect_bind(move |_, obj| {
            let list_item = obj.downcast_ref::<gtk::ListItem>().unwrap();
            let Some(item_obj) = list_item.item() else {
                return;
            };
            let boxed = item_obj.downcast::<glib::BoxedAnyObject>().unwrap();
            let entry = boxed.borrow::<MediaEntry>().clone();

            let root = list_item.child().unwrap();
            let overlay = root
                .first_child()
                .unwrap()
                .downcast::<gtk::Overlay>()
                .unwrap();
            let (picture, video_icon) = thumbnail_parts(&overlay).unwrap();
            picture.set_paintable(gdk::Paintable::NONE);
            video_icon.set_visible(entry.item.kind == FileKind::Video);

            let text = overlay.next_sibling().unwrap();
            let name_label = text
                .first_child()
                .unwrap()
                .downcast::<gtk::Label>()
                .unwrap();
            let meta_label = next_label(&name_label);
            let status_label = next_label(&text);
            let size_label = next_label(&status_label);

            name_label.set_label(&entry.display_name());
            meta_label.set_label(&MediaEntry::caption([
                Some(entry.type_label().to_string()),
                entry.date_label(),
            ]));
            status_label.set_label(entry.status_label().unwrap_or_default());
            size_label.set_label(&format_bytes(entry.item.total_size()));

            this.request_thumbnail(&entry, &picture);
        });

        let active_pics = Rc::clone(&self.active_pictures);
        factory.connect_unbind(move |_, obj| {
            let list_item = obj.downcast_ref::<gtk::ListItem>().unwrap();
            if let Some((picture, _)) = list_item
                .child()
                .and_then(|c| c.first_child())
                .and_then(|c| c.downcast::<gtk::Overlay>().ok())
                .and_then(|o| thumbnail_parts(&o))
            {
                picture.set_paintable(gdk::Paintable::NONE);
                active_pics.borrow_mut().retain(|(_, _, p, tok)| {
                    if p == &picture {
                        tok.cancel();
                        false
                    } else {
                        true
                    }
                });
            }
        });

        factory
    }
}

fn caption_label(css_classes: &[&str]) -> gtk::Label {
    gtk::Label::builder()
        .xalign(0.0)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .css_classes(css_classes.to_vec())
        .build()
}

fn next_label(widget: &impl IsA<gtk::Widget>) -> gtk::Label {
    widget
        .next_sibling()
        .and_then(|w| w.downcast::<gtk::Label>().ok())
        .expect("tile layout has a label here")
}

fn decode_scaled_texture(bytes: &[u8], orientation: Option<u16>) -> Option<gdk::Texture> {
    let stream = gio::MemoryInputStream::from_bytes(&glib::Bytes::from(bytes));
    let pixbuf = gtk::gdk_pixbuf::Pixbuf::from_stream_at_scale(
        &stream,
        THUMB_MAX_DIM,
        THUMB_MAX_DIM,
        true,
        gio::Cancellable::NONE,
    )
    .ok()?;

    let rotated = match orientation {
        Some(3) => pixbuf.rotate_simple(gtk::gdk_pixbuf::PixbufRotation::Upsidedown),
        Some(6) => pixbuf.rotate_simple(gtk::gdk_pixbuf::PixbufRotation::Clockwise),
        Some(8) => pixbuf.rotate_simple(gtk::gdk_pixbuf::PixbufRotation::Counterclockwise),
        _ => Some(pixbuf),
    }?;

    Some(gdk::Texture::for_pixbuf(&rotated))
}

#[cfg(test)]
mod tests {
    use super::TextureLru;

    #[test]
    fn evicts_least_recently_used_entry() {
        let mut cache = TextureLru::new(2);
        cache.insert("a".to_string(), 1);
        cache.insert("b".to_string(), 2);
        // Promote "a" so "b" becomes least recently used.
        assert_eq!(cache.get("a"), Some(1));
        cache.insert("c".to_string(), 3);

        assert_eq!(cache.get("b"), None);
        assert_eq!(cache.get("a"), Some(1));
        assert_eq!(cache.get("c"), Some(3));
    }

    #[test]
    fn updates_existing_key_without_evicting() {
        let mut cache = TextureLru::new(2);
        cache.insert("a".to_string(), 1);
        cache.insert("b".to_string(), 2);
        cache.insert("a".to_string(), 10);

        assert_eq!(cache.get("a"), Some(10));
        assert_eq!(cache.get("b"), Some(2));
        cache.insert("c".to_string(), 3);
        assert_eq!(cache.get("a"), None);
        assert_eq!(cache.get("b"), Some(2));
        assert_eq!(cache.get("c"), Some(3));
    }

    #[test]
    fn clear_empties_entries_and_order() {
        let mut cache = TextureLru::new(2);
        cache.insert("a".to_string(), 1);
        cache.clear();
        assert_eq!(cache.get("a"), None);
        cache.insert("b".to_string(), 2);
        cache.insert("c".to_string(), 3);
        assert_eq!(cache.get("b"), Some(2));
        assert_eq!(cache.get("c"), Some(3));
    }
}
