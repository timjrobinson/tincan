//! Finding a driver's library when its encoder is first wanted. Nothing here is linked
//! against: a computer without the library simply gets an error, and the next encoder.

use std::sync::OnceLock;

use anyhow::{anyhow, Result};
use libloading::Library;

/// Opens a library that comes with a graphics driver, by name.
///
/// On Windows only from the system's own folder, which is where the drivers put theirs:
/// by a bare name Windows would also look in the folder the program was started from and
/// along `PATH`, and on a computer without that driver would run whatever is there under
/// the name. On Linux by the loader's usual road, which no ordinary user can add to.
///
/// # Safety
/// Loading a library runs its start-up code; the name has to be one of a driver's own.
pub(crate) unsafe fn open(name: &str) -> std::result::Result<Library, libloading::Error> {
    #[cfg(windows)]
    {
        use libloading::os::windows::{Library as System, LOAD_LIBRARY_SEARCH_SYSTEM32};
        // SAFETY: as this function's own.
        unsafe { System::load_with_flags(name, LOAD_LIBRARY_SEARCH_SYSTEM32) }.map(Library::from)
    }
    #[cfg(not(windows))]
    {
        // SAFETY: as this function's own.
        unsafe { Library::new(name) }
    }
}

/// Loads something once for as long as the program runs, and remembers a failure too.
pub(crate) fn once<T>(
    cell: &'static OnceLock<std::result::Result<T, String>>,
    load: impl FnOnce() -> Result<T>,
) -> Result<&'static T> {
    cell.get_or_init(|| load().map_err(|err| format!("{err:#}")))
        .as_ref()
        .map_err(|err| anyhow!("{err}"))
}
