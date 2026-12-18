//! Audio Units of a `.component` bundle that is not installed: the version 2 units its
//! `Info.plist` lists under `AudioComponents`, each made by the factory function it names.
//!
//! The system finds Audio Units only by description, never by path, so the bundle's units are
//! registered in this process, at the highest version: of the units with one description,
//! `AUAudioUnit` makes the newest, so the bundle's unit stands in for any installed one.
//! A bundle is loaded and registered once per process; it stays loaded.

use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::ptr::NonNull;
use std::sync::Mutex;

use objc2_audio_toolbox::{
    AudioComponentDescription, AudioComponentPlugInInterface, AudioComponentRegister,
};
use objc2_core_foundation::{
    CFArray, CFBundle, CFDictionary, CFNumber, CFString, CFType, CFURL, ConcreteType,
};
use plughost_core::{PluginId, PluginInfo};

use super::components::{description, plugin_info, supported};
use super::errors::AuError;

/// Above any version an installed unit can have, whether versions compare as signed or
/// unsigned numbers.
const VERSION: u32 = i32::MAX as u32;

type Factory = unsafe extern "C-unwind" fn(
    NonNull<AudioComponentDescription>,
) -> *mut AudioComponentPlugInInterface;

/// The units of each bundle registered in this process.
static REGISTERED: Mutex<Vec<(PathBuf, Vec<PluginInfo>)>> = Mutex::new(Vec::new());

/// The classes of the units the bundle lists, after registering them in this process. No unit is
/// made, but registering loads the bundle's executable, which runs the code it runs on loading,
/// as a host that loads one of its units from the registry does.
///
/// # Errors
///
/// Fails when the bundle cannot be read or its units cannot be registered.
pub fn classes(bundle: &Path) -> Result<Vec<PluginInfo>, crate::Error> {
    Ok(register(bundle)?)
}

/// Registers the bundle's units in this process and returns the class of the unit `id`.
pub(crate) fn unit(bundle: &Path, id: &PluginId) -> Result<PluginInfo, AuError> {
    register(bundle)?
        .into_iter()
        .find(|info| &info.id == id)
        .ok_or_else(|| AuError::BundleClass(id.class_id().to_string()))
}

fn register(bundle: &Path) -> Result<Vec<PluginInfo>, AuError> {
    let mut registered = REGISTERED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((_, classes)) = registered.iter().find(|(path, _)| path == bundle) {
        return Ok(classes.clone());
    }
    let invalid = || AuError::Bundle(bundle.to_path_buf());
    let native = CFURL::from_directory_path(bundle)
        .and_then(|url| CFBundle::new(None, Some(&url)))
        .ok_or_else(invalid)?;
    let info = native.info_dictionary().ok_or_else(invalid)?;
    let entries = value::<CFArray>(&info, "AudioComponents").ok_or_else(invalid)?;
    // SAFETY: loads the bundle's code, as a host loading one of its units from the registry does.
    if !unsafe { native.load_executable() } {
        return Err(invalid());
    }
    let mut classes = Vec::new();
    // SAFETY: an `AudioComponents` array holds dictionaries, which are CF objects.
    let entries = unsafe { entries.cast_unchecked::<CFType>() };
    for entry in entries.to_vec() {
        let Some(entry) = entry.downcast_ref::<CFDictionary>() else {
            return Err(invalid());
        };
        let code = |key| value::<CFString>(entry, key).and_then(four_char_code);
        let (Some(component_type), Some(subtype), Some(manufacturer)) =
            (code("type"), code("subtype"), code("manufacturer"))
        else {
            return Err(invalid());
        };
        if !supported(component_type) {
            continue;
        }
        let name = value::<CFString>(entry, "name")
            .ok_or_else(invalid)?
            .to_string();
        let version = value::<CFNumber>(entry, "version")
            .and_then(CFNumber::as_i64)
            .and_then(|version| u32::try_from(version).ok())
            .ok_or_else(invalid)?;
        let factory_name = value::<CFString>(entry, "factoryFunction").ok_or_else(invalid)?;
        let address = native.function_pointer_for_name(Some(factory_name));
        if address.is_null() {
            return Err(AuError::Factory(factory_name.to_string()));
        }
        // SAFETY: the bundle names this function as its units' factory, which has the factory's
        // signature.
        let factory = unsafe { std::mem::transmute::<*mut c_void, Factory>(address) };
        let mut unit = description(component_type, subtype, manufacturer);
        // SAFETY: the description and name are valid for the call, and the factory makes units of
        // this description.
        unsafe {
            AudioComponentRegister(
                NonNull::from(&mut unit),
                &CFString::from_str(&name),
                VERSION,
                Some(factory),
            )
        };
        classes.push(plugin_info(&unit, &name, version, false));
    }
    // The registered units keep using the bundle's code for the life of the process.
    std::mem::forget(native);
    registered.push((bundle.to_path_buf(), classes.clone()));
    Ok(classes)
}

/// The value of `key` in `dictionary` when it has type `T`.
fn value<'a, T: ConcreteType>(dictionary: &'a CFDictionary, key: &str) -> Option<&'a T> {
    let key = CFString::from_str(key);
    // SAFETY: a property list dictionary's keys and values are CF objects; the value lives as
    // long as the dictionary.
    let value = unsafe { dictionary.value((&raw const *key).cast()) };
    // SAFETY: a non-null value is a CF object.
    unsafe { value.cast::<CFType>().as_ref() }?.downcast_ref::<T>()
}

/// A four-character code such as `aufx`, big-endian.
fn four_char_code(code: &CFString) -> Option<u32> {
    let code = code.to_string();
    let bytes: [u8; 4] = code.as_bytes().try_into().ok()?;
    Some(u32::from_be_bytes(bytes))
}
