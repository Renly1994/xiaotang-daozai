//! 系统文件缩略图 / 图标。
//!
//! 文件夹用系统图标，其余文件优先用 `IShellItemImageFactory` 取 96 px 内容缩略图，
//! 失败再用 `SHGetFileInfoW` 取 32 px 大图标；都失败返回 `None`，界面改画矢量文件图标。

use eframe::egui::{self,ColorImage};
use std::path::{Path,PathBuf};
use std::collections::{HashMap,HashSet};
use std::sync::mpsc::{self,Receiver,SyncSender};

#[derive(Clone)]
pub(crate) struct Preview {pub image:Option<egui::TextureHandle>,pub metadata:String}
struct Loaded {image:Option<ColorImage>,metadata:String}
type ResultItem=(PathBuf,Loaded);

#[derive(Default)]
pub(crate) struct Cache {
    entries:HashMap<PathBuf,(Preview,u64)>,pending:HashSet<PathBuf>,
    worker:Option<(SyncSender<PathBuf>,Receiver<ResultItem>)>,generation:u64,
}

impl Cache {
    fn start(&mut self,ctx:egui::Context,load:impl Fn(&Path)->Loaded+Send+'static){
        let(tx,requests)=mpsc::sync_channel::<PathBuf>(8);let(results,rx)=mpsc::sync_channel(8);
        std::thread::Builder::new().name("daozai-thumbnails".into()).spawn(move||{
            while let Ok(path)=requests.recv(){
                let preview=load(&path);
                if results.send((path,preview)).is_err(){break;}
                ctx.request_repaint();
            }
        }).ok();
        self.worker=Some((tx,rx));
    }
    pub fn get(&mut self,ctx:&egui::Context,path:&Path)->Option<Preview>{
        if self.worker.is_none(){self.start(ctx.clone(),load_preview);}
        let(tx,rx)=self.worker.as_ref().unwrap();
        while let Ok((path,loaded))=rx.try_recv(){
            if !self.pending.remove(&path){continue;}
            if self.entries.len()>=32{
                if let Some(oldest)=self.entries.iter().min_by_key(|(_,(_,used))|used).map(|(path,_)|path.clone()){self.entries.remove(&oldest);}
            }
            let image=loaded.image.map(|image|ctx.load_texture(format!("shelf:{}",path.display()),image,egui::TextureOptions::LINEAR));
            self.entries.insert(path,(Preview{image,metadata:loaded.metadata},self.generation));
        }
        self.generation=self.generation.wrapping_add(1);
        if let Some((preview,used))=self.entries.get_mut(path){*used=self.generation;return Some(preview.clone());}
        if !self.pending.contains(path) && tx.try_send(path.to_path_buf()).is_ok(){self.pending.insert(path.to_path_buf());}
        None
    }
    pub fn retain(&mut self,paths:&[PathBuf]){
        self.entries.retain(|path,_|paths.contains(path));self.pending.retain(|path|paths.contains(path));
    }
    pub fn remove(&mut self,path:&Path){self.entries.remove(path);self.pending.remove(path);}
    pub fn clear(&mut self){self.entries.clear();self.pending.clear();}
    #[cfg(target_os = "macos")]
    pub(crate) fn release_previews(&mut self) -> usize {
        let count = self.entries.len();
        // 释放缓存和队列。已经在生成的预览不会重新填回缓存。
        *self = Self::default();
        count
    }
}

fn load_preview(path:&Path)->Loaded {
    let info=std::fs::metadata(path);
    let is_dir=info.as_ref().is_ok_and(|metadata|metadata.is_dir());
    let metadata=info.map(|metadata|if is_dir{"文件夹".into()}else{crate::model::human_size(metadata.len())}).unwrap_or_else(|_|"已移动".into());
    Loaded{image:file_icon(path,is_dir),metadata}
}

fn preview_image(width:usize,height:usize,pixels:Vec<u8>)->Option<ColorImage>{
    let image=image::RgbaImage::from_raw(width as u32,height as u32,pixels)?;
    let image=image::DynamicImage::ImageRgba8(image).thumbnail(96,96).to_rgba8();
    Some(ColorImage::from_rgba_premultiplied([image.width()as usize,image.height()as usize],image.as_raw()))
}

fn file_icon(path: &Path, is_dir: bool) -> Option<ColorImage> {
    if is_dir && path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("app")) {
        return app_bundle_icon(path);
    }
    None
}

pub(crate) fn app_icon(path: &Path) -> Option<ColorImage> {
    app_bundle_icon(path)
}

#[allow(dead_code)]
pub(crate) fn launcher_icon(path: &Path) -> Option<ColorImage> {
    app_bundle_icon(path)
}

fn app_bundle_icon(app_bundle: &Path) -> Option<ColorImage> {
    let resources = app_bundle.join("Contents/Resources");
    let entries = std::fs::read_dir(&resources).ok()?;
    let mut best: Option<(usize, ColorImage)> = None;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("icns")) {
            continue;
        }
        let Ok(bytes) = std::fs::read(&path) else { continue };
        if bytes.len() < 16 || &bytes[..4] != b"icns" {
            continue;
        }
        let mut offset = 8usize;
        while offset + 8 <= bytes.len() {
            let chunk_len = u32::from_be_bytes(bytes[offset + 4..offset + 8].try_into().ok()?) as usize;
            if chunk_len < 8 || offset + chunk_len > bytes.len() {
                break;
            }
            let payload = &bytes[offset + 8..offset + chunk_len];
            if payload.starts_with(b"\x89PNG\r\n\x1a\n") {
                if let Ok(decoded) = image::load_from_memory_with_format(payload, image::ImageFormat::Png) {
                    let area = (decoded.width() as usize) * (decoded.height() as usize);
                    if best.as_ref().is_none_or(|(prev, _)| area > *prev) {
                        let rgba = decoded.thumbnail(96, 96).to_rgba8();
                        let img = ColorImage::from_rgba_unmultiplied(
                            [rgba.width() as usize, rgba.height() as usize],
                            rgba.as_raw(),
                        );
                        best = Some((area, img));
                    }
                }
            }
            offset += chunk_len;
        }
        if best.is_some() {
            break;
        }
    }
    best.map(|(_, img)| img)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration,Instant};

    #[test]
    fn oversized_shell_thumbnails_are_reduced_before_upload(){
        let preview=preview_image(1024,512,vec![255;1024*512*4]).unwrap();
        assert_eq!(preview.size,[96,48]);
        assert!(preview.pixels.len()<=96*96,"缩略图插件返回大图时也必须限制单项内存");
    }
    #[test]
    fn slow_preview_keeps_ui_nonblocking_and_requests_bounded(){
        let ctx=egui::Context::default();let mut cache=Cache::default();
        let(started,ready)=mpsc::channel();let(release,blocked)=mpsc::channel();
        cache.start(ctx.clone(),move|_|{
            let _=started.send(());let _=blocked.recv();
            Loaded{image:None,metadata:"文件夹".into()}
        });
        let path=Path::new("blocked-preview");
        assert!(cache.get(&ctx,path).is_none());
        ready.recv_timeout(Duration::from_secs(2)).unwrap();
        let at=Instant::now();
        for _ in 0..100 {assert!(cache.get(&ctx,path).is_none());}
        assert!(at.elapsed()<Duration::from_millis(200),"慢磁盘或缩略图插件不能阻塞界面");
        assert_eq!(cache.pending.len(),1,"同一文件不能反复排队");
        for i in 0..100{cache.get(&ctx,Path::new(&format!("queued-{i}")));}
        assert!(cache.pending.len()<=9,"在途请求和排队请求必须有上限");
        release.send(()).unwrap();
    }

    #[test]
    fn preview_cache_bounds_textures_and_releases_them_when_cleared(){
        let ctx=egui::Context::default();let mut cache=Cache::default();
        cache.start(ctx.clone(),|_|Loaded{image:Some(ColorImage::new([8,8],egui::Color32::WHITE)),metadata:"1 KB".into()});
        for i in 0..40{
            let path=PathBuf::from(format!("preview-{i}"));let deadline=Instant::now()+Duration::from_secs(2);
            while cache.get(&ctx,&path).is_none(){assert!(Instant::now()<deadline);std::thread::sleep(Duration::from_millis(1));}
        }
        assert_eq!(cache.entries.len(),32);
        assert!(ctx.tex_manager().read().num_allocated()<=33,"滚动大量文件不能无限保留 GPU 缩略图");
        cache.clear();
        assert!(ctx.tex_manager().read().num_allocated()<=1,"清空置物架后应释放缩略图纹理");
    }
}
