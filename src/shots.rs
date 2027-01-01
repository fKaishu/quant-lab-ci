//! 画面に出た全部のこまを受け取り、1点の色を見る。短い1こまも見落とさないため。検査役だけが使う。
use crate::{
    bar::Spans,
    driver::{near, RED},
};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use windows::{
    core::{Interface, Result},
    Win32::Graphics::{
        Direct3D::D3D_DRIVER_TYPE_UNKNOWN,
        Direct3D11::*,
        Dxgi::{Common::DXGI_SAMPLE_DESC, *},
    },
};

pub struct Shots {
    /// 円の色がなかった区間。時刻は、こまを受け取った時
    pub gone: Spans,
    pub lost: u32,
    pub frames: u32,
    /// まとめて届いたため、中身を見られなかったこま
    pub skipped: u32,
    error: String,
}
impl Shots {
    pub fn show(&self) -> String {
        let Shots { gone, lost, frames, skipped, error } = self;
        format!("円なし{lost}/{frames} 見落とし{skipped} {}{error}", gone.show())
    }
}
pub struct Camera {
    at: (i32, i32),
    context: ID3D11DeviceContext,
    copy: IDXGIOutputDuplication,
    small: ID3D11Texture2D,
}
// 作った後は、1つのスレッドだけが使う
unsafe impl Send for Camera {}

impl Camera {
    pub fn new(at: (i32, i32)) -> Option<Camera> {
        match unsafe { Self::open(at) } {
            Ok(c) => Some(c),
            Err(e) => {
                println!("観測 全部のこまを見る方法が使えない: {e}");
                None
            }
        }
    }
    unsafe fn open(at: (i32, i32)) -> Result<Camera> {
        let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
        let mut n = 0;
        // 画面がつながっている装置を探す
        let (adapter, output) = loop {
            let a = factory.EnumAdapters1(n)?;
            if let Ok(o) = a.EnumOutputs(0) {
                break (a, o);
            }
            n += 1;
        };
        let (mut device, mut context) = (None, None);
        D3D11CreateDevice(
            &adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            Default::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )?;
        let (Some(device), Some(context)) = (device, context) else {
            return Err(windows::core::Error::from_hresult(windows::Win32::Foundation::E_FAIL));
        };
        let copy = output.cast::<IDXGIOutput1>()?.DuplicateOutput(&device)?;
        let desc = D3D11_TEXTURE2D_DESC {
            Width: 1,
            Height: 1,
            MipLevels: 1,
            ArraySize: 1,
            Format: copy.GetDesc().ModeDesc.Format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_STAGING,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            ..Default::default()
        };
        let mut small = None;
        device.CreateTexture2D(&desc, None, Some(&mut small))?;
        let small = small.ok_or(windows::core::Error::from_hresult(windows::Win32::Foundation::E_FAIL))?;
        Ok(Camera { at, context, copy, small })
    }
    unsafe fn color(&self, screen: &IDXGIResource) -> Result<[i32; 3]> {
        let screen: ID3D11Texture2D = screen.cast()?;
        let (x, y) = (self.at.0 as u32, self.at.1 as u32);
        let one = D3D11_BOX { left: x, top: y, front: 0, right: x + 1, bottom: y + 1, back: 1 };
        self.context.CopySubresourceRegion(&self.small, 0, 0, 0, 0, &screen, 0, Some(&one));
        let mut m = D3D11_MAPPED_SUBRESOURCE::default();
        self.context.Map(&self.small, 0, D3D11_MAP_READ, 0, Some(&mut m))?;
        let c = *(m.pData as *const [u8; 4]);
        self.context.Unmap(&self.small, 0);
        // 青、緑、赤の順に並ぶ
        Ok([c[2] as i32, c[1] as i32, c[0] as i32])
    }
    /// `end` になるまで、画面が変わるたびに届くこまを見る
    pub fn film(self, end: &AtomicBool, now: impl Fn() -> u64) -> Shots {
        let mut s = Shots { gone: Spans::default(), lost: 0, frames: 0, skipped: 0, error: String::new() };
        while !end.load(SeqCst) {
            let (mut info, mut screen) = (DXGI_OUTDUPL_FRAME_INFO::default(), None);
            match unsafe { self.copy.AcquireNextFrame(50, &mut info, &mut screen) } {
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => continue,
                Err(e) => {
                    s.error = format!(" 途中で止まった: {e}");
                    break;
                }
                Ok(()) => {}
            }
            // 最初の1枚は、今の画面。カーソルだけが動いた時は、画面のこまではない
            if info.LastPresentTime != 0 || s.frames == 0 {
                if let Some(Ok(c)) = screen.as_ref().map(|t| unsafe { self.color(t) }) {
                    let red = near(c, RED);
                    if s.frames > 0 {
                        s.skipped += info.AccumulatedFrames.saturating_sub(1);
                    }
                    s.frames += 1;
                    s.lost += !red as u32;
                    s.gone.add(!red, now());
                }
            }
            drop(screen);
            let _ = unsafe { self.copy.ReleaseFrame() };
        }
        s.gone.add(false, now());
        s
    }
}
