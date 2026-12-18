//! Android entry point (NativeActivity): sets the data dir, asks for the microphone, starts the UI.
use eframe::{egui_winit::winit::platform::android::{activity::AndroidApp, EventLoopBuilderExtAndroid}, NativeOptions};
use jni::{objects::JObject, JavaVM};

fn request_mic(app: &AndroidApp) {
    // Runtime permission: Activity.requestPermissions(new String[]{RECORD_AUDIO}, 1)
    let res = (|| -> jni::errors::Result<()> {
        let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr() as *mut _)? };
        let mut env = vm.attach_current_thread()?;
        let act = unsafe { JObject::from_raw(app.activity_as_ptr() as *mut _) };
        let perm = env.new_string("android.permission.RECORD_AUDIO")?;
        let init = JObject::null();
        let arr = env.new_object_array(1, "java/lang/String", &init)?;
        env.set_object_array_element(&arr, 0, perm)?;
        env.call_method(&act, "requestPermissions", "([Ljava/lang/String;I)V", &[(&arr).into(), 1.into()])?;
        Ok(())
    })();
    if let Err(e) = res {
        tracing::warn!("microphone permission request failed: {e}");
    }
}

#[no_mangle]
fn android_main(app: AndroidApp) {
    if let Some(dir) = app.internal_data_path() {
        std::env::set_var("DUSKHOPE_CONFIG_DIR", dir);
    }
    request_mic(&app);
    let mut opts = NativeOptions::default();
    opts.event_loop_builder = Some(Box::new({
        let app = app.clone();
        move |b| {
            b.with_android_app(app);
        }
    }));
    if let Err(e) = crate::run(opts) {
        tracing::error!("ui exited: {e}");
    }
}
