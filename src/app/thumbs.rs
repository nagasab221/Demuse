//! Preview pictures, loaded in the background and kept small.

use crate::video::{self, Videos};
use eframe::egui::{self, pos2, vec2, Color32, ColorImage, Rect, TextureHandle, Ui};
use std::collections::HashMap;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, PartialEq, Eq, Hash)]
pub enum Key {
    /// A video on the list, whose picture is kept on disk.
    Job(u64),
    /// From a page that's being looked at, and whether it's shown large.
    Page(String, bool),
}

enum Pic {
    /// How often it didn't work before.
    Coming(u32),
    None(u32, Instant),
    /// The texture belongs to one window; the picture outlives it.
    Here(Arc<ColorImage>, Option<TextureHandle>),
}

type Window = Arc<Mutex<Option<egui::Context>>>;

pub struct Thumbs {
    all: HashMap<Key, Pic>,
    ask: Sender<(Key, String)>,
    got: Receiver<(Key, Option<ColorImage>)>,
}

impl Thumbs {
    pub fn new(vids: Arc<Videos>, window: Window) -> Thumbs {
        let (ask, asked) = channel::<(Key, String)>();
        let (tx, got) = channel();
        let asked = Arc::new(Mutex::new(asked));
        for _ in 0..4 {
            let (asked, tx, vids, window) = (asked.clone(), tx.clone(), vids.clone(), window.clone());
            std::thread::spawn(move || loop {
                let next = asked.lock().unwrap_or_else(|p| p.into_inner()).recv();
                let Ok((key, url)) = next else { return };
                let (data, wide) = match &key {
                    Key::Job(id) => (vids.thumb(*id, &url), 176),
                    Key::Page(_, large) => (video::picture(&url), if *large { 512 } else { 176 }),
                };
                if tx.send((key, data.and_then(|d| decode(&d, wide)))).is_err() {
                    return;
                }
                if let Some(c) = &*window.lock().unwrap_or_else(|p| p.into_inner()) {
                    c.request_repaint();
                }
            });
        }
        Thumbs { all: HashMap::new(), ask, got }
    }

    /// Textures die with their window.
    pub fn new_window(&mut self) {
        for p in self.all.values_mut() {
            if let Pic::Here(_, t) = p {
                *t = None;
            }
        }
    }

    /// Lets go of pictures that aren't needed any more.
    pub fn keep(&mut self, wanted: impl Fn(&Key) -> bool) {
        self.all.retain(|k, _| wanted(k));
    }

    /// Fills `rect` with the picture; false while there's none.
    pub fn paint(&mut self, ui: &Ui, rect: Rect, key: Key, url: Option<&str>, round: u8) -> bool {
        while let Ok((k, p)) = self.got.try_recv() {
            if let Some(slot) = self.all.get_mut(&k) {
                let failed = if let Pic::Coming(n) = slot { *n + 1 } else { 1 };
                *slot = p.map_or(Pic::None(failed, Instant::now()), |p| Pic::Here(Arc::new(p), None));
            }
        }
        let Some(url) = url else { return false };
        let ask = &self.ask;
        let pic = self.all.entry(key.clone()).or_insert_with(|| {
            let _ = ask.send((key.clone(), url.into()));
            Pic::Coming(0)
        });
        // It may only have been a bad moment.
        if let Pic::None(n @ 1..4, since) = pic {
            let wait = Duration::from_secs(4 << *n);
            if since.elapsed() >= wait {
                let _ = ask.send((key, url.into()));
                *pic = Pic::Coming(*n);
            } else {
                ui.ctx().request_repaint_after(wait - since.elapsed());
            }
        }
        let Pic::Here(image, texture) = pic else { return false };
        let t = texture.get_or_insert_with(|| ui.ctx().load_texture("thumb", image.clone(), egui::TextureOptions::LINEAR));
        // Cut to the frame's shape, from the middle.
        let (size, want) = (t.size_vec2(), rect.width() / rect.height());
        let part = if size.x / size.y > want { vec2(want * size.y / size.x, 1.0) } else { vec2(1.0, size.x / want / size.y) };
        let uv = Rect::from_center_size(pos2(0.5, 0.5), part);
        egui::Image::from_texture(&*t).uv(uv).corner_radius(round).tint(Color32::WHITE).paint_at(ui, rect);
        true
    }
}

fn decode(data: &[u8], wide: u32) -> Option<ColorImage> {
    let mut r = image::ImageReader::new(std::io::Cursor::new(data)).with_guessed_format().ok()?;
    let mut most = image::Limits::default();
    (most.max_image_width, most.max_image_height) = (Some(10_000), Some(10_000));
    r.limits(most);
    let i = r.decode().ok()?;
    let i = if i.width() > wide { i.resize(wide, u32::MAX, image::imageops::FilterType::Triangle) } else { i }.to_rgba8();
    Some(ColorImage::from_rgba_unmultiplied([i.width() as usize, i.height() as usize], i.as_raw()))
}

#[cfg(test)]
mod tests {
    #[test]
    fn odd_pictures_do_no_harm() {
        assert!(super::decode(b"<html>", 100).is_none() && super::decode(b"", 100).is_none());
        let png = include_bytes!("../../assets/demuse-128.png");
        assert_eq!(super::decode(png, 64).unwrap().size, [64, 64]);
    }
}
