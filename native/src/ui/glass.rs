//! 独立预览的本机外观。草稿与已应用的贴图分开持有，取消只丢弃草稿。
mod curve;
mod editor;
mod render;
#[cfg(test)]
mod tests;

use super::glass_store::{self, GlassPrefs, PendingImage, Wallpaper, WallpaperSource};
use super::*;
use render::Textures;
use std::path::Path;

pub(super) use render::{finish_frame, plate, skin};

#[derive(Clone, Default)]
struct Look {
    prefs: GlassPrefs,
    photo: Option<Textures>,
}

struct Draft {
    look: Look,
    tint_hex: String,
    accent_hex: String,
    pending: Option<Arc<PendingImage>>,
    remove: bool,
    offer_removal: bool,
    warning: Option<String>,
}

impl Draft {
    fn new(look: Look) -> Self {
        Self {
            tint_hex: editor::hex(look.prefs.tint),
            accent_hex: editor::hex(look.prefs.accent),
            look,
            pending: None,
            remove: false,
            offer_removal: false,
            warning: None,
        }
    }

    fn select(&mut self, source: WallpaperSource, photo: Option<Textures>) {
        self.look.prefs.wallpaper = source;
        self.look.photo = photo;
        self.pending = None;
        if source == WallpaperSource::Custom {
            self.remove = false;
        }
        self.warning = None;
        self.offer_removal = false;
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Work {
    Init,
    Read,
    ReadCustom,
    Pick,
    Save,
}
enum Reply {
    Prefs(GlassPrefs, bool),
    MissingCustom,
    Photo(WallpaperSource, Textures),
    Picked(Option<(Arc<PendingImage>, Textures)>),
    Saved(GlassPrefs, bool),
}
type ResultRx = mpsc::Receiver<Result<Reply, String>>;

#[derive(Default)]
pub(super) struct Appearance {
    data: PathBuf,
    saved: Look,
    // 已确认存在的本机副本与当前壁纸来源无关，切换、取消和预览新图不改变此值。
    has_custom: bool,
    draft: Option<Draft>,
    work: Option<(Work, ResultRx)>,
    want_open: bool,
    // 同一次编辑来回切换内置图时不重复解码。
    dragon: Option<Textures>,
    gradient: Option<(bool, Textures)>,
    gradient_rx: Option<render::GradientRx>,
    warning: Option<String>,
}

impl Appearance {
    pub(super) fn new(ctx: &egui::Context, data: &Path, demo_capture: bool) -> Self {
        let mut state = Self {
            data: data.to_owned(),
            ..Self::default()
        };
        state.run(ctx, Work::Init, move |data, _| {
            // 仅给既有的临时演示截图选材质；不接收目录或图片路径，不写偏好。
            if demo_capture {
                let wallpaper = match std::env::var("PHUKET_QA_GLASS").as_deref() {
                    Ok("dragon") => Some(WallpaperSource::Dragon),
                    Ok("mist") => Some(WallpaperSource::None),
                    _ => None,
                };
                if let Some(wallpaper) = wallpaper {
                    return Ok(Reply::Prefs(
                        GlassPrefs {
                            enabled: true,
                            wallpaper,
                            ..Default::default()
                        },
                        false,
                    ));
                }
            }
            let (prefs, has_custom) = glass_store::load_state(data)?;
            Ok(Reply::Prefs(prefs, has_custom))
        });
        state
    }

    pub(super) fn is_open(&self) -> bool {
        self.want_open || self.draft.is_some()
    }

    pub(super) fn open(&mut self) {
        if self.work.is_some() {
            self.want_open = true;
        } else if self.draft.is_none() {
            self.want_open = false;
            self.draft = Some(Draft::new(self.saved.clone()));
        }
    }

    pub(super) fn busy(&self) -> bool {
        self.work.is_some()
    }

    pub(super) fn ready_to_capture(&self) -> bool {
        !self.busy() && self.gradient_rx.is_none()
    }

    fn working(&self, kind: Work) -> bool {
        matches!(&self.work, Some((k, _)) if *k == kind)
    }

    fn cancel(&mut self) {
        if !self.working(Work::Save) {
            // 关闭预览时丢弃本次接收端，迟到的解码或选择结果不可能写进另一次编辑。
            if self.draft.take().is_some() {
                self.work = None;
                self.dragon = None;
            }
            self.want_open = false;
        }
    }

    fn run(
        &mut self,
        ctx: &egui::Context,
        kind: Work,
        action: impl FnOnce(&Path, &egui::Context) -> Result<Reply, String> + Send + 'static,
    ) {
        if self.busy() {
            return;
        }
        let data = self.data.clone();
        let (send, recv) = mpsc::channel();
        let repaint = ctx.clone();
        self.work = Some((kind, recv));
        if std::thread::Builder::new()
            .name("本机外观".into())
            .spawn(move || {
                let result = action(&data, &repaint);
                if send.send(result).is_ok() {
                    repaint.request_repaint();
                }
            })
            .is_err()
        {
            ctx.request_repaint();
        }
    }

    fn load(&mut self, ctx: &egui::Context, source: WallpaperSource) {
        if self.busy() {
            return;
        }
        if let Some(draft) = &mut self.draft {
            let cached = if self.saved.prefs.wallpaper == source {
                self.saved.photo.clone()
            } else if source == WallpaperSource::Dragon {
                self.dragon.clone()
            } else {
                None
            };
            if cached.is_some() || source == WallpaperSource::None {
                draft.select(source, cached);
                return;
            }
        }
        let job = if source == WallpaperSource::Custom {
            Work::ReadCustom
        } else {
            Work::Read
        };
        self.run(ctx, job, move |data, ctx| {
            let Some(image) = glass_store::load_wallpaper(data, source)? else {
                return Ok(Reply::MissingCustom);
            };
            Ok(Reply::Photo(source, Textures::upload(ctx, &image)))
        });
    }

    fn pick(&mut self, ctx: &egui::Context) {
        self.run(ctx, Work::Pick, |_, ctx| {
            let picked = glass_store::pick_wallpaper()?.map(|pending| {
                let photo = Textures::upload(ctx, &pending.wallpaper);
                (Arc::new(pending), photo)
            });
            Ok(Reply::Picked(picked))
        });
    }

    fn apply(&mut self, ctx: &egui::Context) {
        let Some(draft) = &self.draft else { return };
        if self.busy() || draft.invalid_hex() {
            return;
        }
        let mut prefs = draft.look.prefs;
        // 经典页不显示壁纸操作，不能暗中提交隐藏的新图或删除意向。
        if !prefs.enabled && (draft.pending.is_some() || draft.remove) {
            prefs.wallpaper = self.saved.prefs.wallpaper;
        }
        let remove = prefs.enabled && draft.remove;
        let pending = draft.pending.clone().filter(|_| prefs.enabled);
        self.run(ctx, Work::Save, move |data, _| {
            let has_custom = glass_store::apply_prefs(data, &prefs, pending.as_deref(), remove)?;
            Ok(Reply::Saved(prefs, has_custom))
        });
    }

    pub(super) fn poll(&mut self, ctx: &egui::Context) {
        let Some((_, rx)) = &self.work else { return };
        let message = match rx.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => {
                ctx.request_repaint_after(Duration::from_millis(150));
                return;
            }
            Err(_) => Err("外观任务意外停止，请重试。".into()),
        };
        let saving = self.working(Work::Save);
        let reading_custom = self.working(Work::ReadCustom);
        self.work = None;
        match message {
            Ok(Reply::Prefs(prefs, has_custom)) => {
                self.has_custom = has_custom;
                self.saved.prefs = prefs;
                if prefs.enabled && prefs.wallpaper != WallpaperSource::None {
                    self.load(ctx, prefs.wallpaper);
                }
            }
            Ok(Reply::MissingCustom) => {
                self.has_custom = false;
                let message = "本机副本已不存在，请从本机重新选图。".to_owned();
                if let Some(draft) = &mut self.draft {
                    draft.warning = Some(message);
                } else {
                    self.saved.prefs.wallpaper = WallpaperSource::None;
                    self.warning = Some(message);
                }
            }
            Ok(Reply::Photo(source, photo)) => {
                if let Some(draft) = &mut self.draft {
                    if source == WallpaperSource::Dragon {
                        self.dragon = Some(photo.clone());
                    }
                    draft.select(source, Some(photo));
                } else {
                    self.saved.photo = Some(photo);
                }
            }
            Ok(Reply::Picked(Some((pending, photo)))) => {
                if let Some(draft) = &mut self.draft {
                    draft.select(WallpaperSource::Custom, Some(photo));
                    draft.pending = Some(pending);
                }
            }
            Ok(Reply::Picked(None)) => {}
            Ok(Reply::Saved(prefs, has_custom)) => {
                self.has_custom = has_custom;
                if let Some(draft) = self.draft.take() {
                    self.saved = draft.look;
                    self.saved.prefs = prefs;
                    if !self.saved.prefs.enabled {
                        self.saved.photo = None;
                    }
                }
                self.dragon = None;
                self.warning = None;
            }
            Err(error) => {
                if let Some(draft) = &mut self.draft {
                    draft.warning = Some(error);
                    draft.offer_removal = reading_custom || (saving && self.has_custom);
                } else {
                    self.saved.prefs.wallpaper = WallpaperSource::None;
                    self.warning = Some(error);
                }
            }
        }
        if self.want_open && !self.busy() {
            self.open();
        }
        ctx.request_repaint();
    }
}
