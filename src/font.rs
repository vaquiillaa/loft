//! The typeface of the app, carried inside the exe so that it looks the same on every computer.
use std::cell::OnceCell;

use windows::core::{Interface, Result};
use windows::Win32::Graphics::DirectWrite::*;

const FILES: &[&[u8]] = &[include_bytes!("../fonts/Medium.ttf"), include_bytes!("../fonts/Regular.ttf"), include_bytes!("../fonts/SemiBold.ttf")];
thread_local! { static OWN: OnceCell<Option<IDWriteFontCollection>> = const { OnceCell::new() }; }

/// If it cannot be made, Windows uses its own letters.
pub fn own(dw: &IDWriteFactory) -> Option<IDWriteFontCollection> { OWN.with(|c| c.get_or_init(|| unsafe { make(dw).ok() }).clone()) }

unsafe fn make(dw: &IDWriteFactory) -> Result<IDWriteFontCollection> {
    let dw: IDWriteFactory5 = dw.cast()?;
    let loader = dw.CreateInMemoryFontFileLoader()?;
    dw.RegisterFontFileLoader(&loader)?;
    let set = dw.CreateFontSetBuilder()?;
    for f in FILES { set.AddFontFile(&loader.CreateInMemoryFontFileReference(&dw, f.as_ptr().cast(), f.len() as u32, None)?)?; }
    dw.CreateFontCollectionFromFontSet(&set.CreateFontSet()?)?.cast()
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_typeface_is_inside() {
        use super::*;
        unsafe {
            let dw: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).unwrap();
            let (mut at, mut there) = (0, Default::default());
            own(&dw).expect("no collection").FindFamilyName(windows::core::w!("Loft Own"), &mut at, &mut there).unwrap();
            assert!(there.as_bool());
        }
    }
}
