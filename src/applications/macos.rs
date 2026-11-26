use egui::ColorImage;
use objc2::rc::autoreleasepool;
use objc2_app_kit::{
    NSApplicationActivationOptions, NSApplicationActivationPolicy, NSBitmapImageFileType,
    NSBitmapImageRep, NSRunningApplication, NSWorkspace,
};
use objc2_foundation::NSDictionary;

use super::{Application, Owner, RunningApps, raster_icon};

/// A running app, to bring forward.
pub(super) struct Target {
    pid: i32,
    /// Its `.app`, where it has one.
    bundle: Option<String>,
}

pub(super) fn activate(targets: &[Target]) -> Result<(), String> {
    let target = &targets[0];

    autoreleasepool(|_| {
        let app = NSRunningApplication::runningApplicationWithProcessIdentifier(target.pid)
            .filter(|app| !app.isTerminated())
            .ok_or("The application has closed.")?;

        // Opening a running app is a Dock click: it comes forward, and
        // unminimizes a window if none shows.
        if let Some(bundle) = &target.bundle
            && shell::quiet_command("open").arg(bundle).spawn().is_ok()
        {
            return Ok(());
        }

        app.unhide();
        if !app.activateWithOptions(NSApplicationActivationOptions::ActivateAllWindows) {
            return Err("macOS didn't bring the application forward.".into());
        }

        Ok(())
    })
}

pub(super) fn collect(apps: &mut RunningApps<'_>) -> Result<Option<&'static str>, String> {
    autoreleasepool(|_| {
        for app in NSWorkspace::sharedWorkspace()
            .runningApplications()
            .to_vec()
        {
            if app.activationPolicy() != NSApplicationActivationPolicy::Regular
                || app.isTerminated()
            {
                continue;
            }
            let path = app.executableURL().and_then(|url| url.path());
            let name = app
                .localizedName()
                .or_else(|| app.executableURL().and_then(|url| url.lastPathComponent()))
                .map_or_else(|| "Application".into(), |name| name.to_string());
            let id = app
                .bundleIdentifier()
                .or(path)
                .map_or_else(|| name.clone(), |id| id.to_string());
            let pid = app.processIdentifier();
            let owner = u32::try_from(pid)
                .ok()
                .filter(|&pid| pid != 0)
                .map(Owner::Pid);
            let target = Target {
                pid,
                bundle: app
                    .bundleURL()
                    .and_then(|url| url.path())
                    .map(|path| path.to_string()),
            };
            apps.add(id, owner, target, || Application {
                name,
                icon: icon(&app),
            });
        }
    });
    Ok(None)
}

fn icon(app: &NSRunningApplication) -> Option<ColorImage> {
    let tiff = app.icon()?.TIFFRepresentation()?;
    let bitmap = NSBitmapImageRep::imageRepWithData(&tiff)?;
    // An empty properties dictionary is valid for PNG output.
    let png = unsafe {
        bitmap.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new())
    }?;
    image::load_from_memory_with_format(&png.to_vec(), image::ImageFormat::Png)
        .ok()
        .map(raster_icon)
}
