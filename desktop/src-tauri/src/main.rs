#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod credentials;
mod engine;
mod path_picker;

use tauri::Manager;

#[tauri::command]
fn credential_status() -> Result<credentials::CredentialStatus, String> {
    credentials::status()
}

#[tauri::command]
fn delete_openrouter_key(
    app: tauri::AppHandle,
    state: tauri::State<'_, engine::EngineManager>,
) -> Result<credentials::CredentialStatus, String> {
    let stop_result = state.stop(Some(&app));
    let delete_result = credentials::delete();
    stop_result?;
    delete_result
}

fn navigation_allowed(url: &tauri::Url) -> bool {
    let packaged_app = (url.scheme() == "tauri" && url.host_str() == Some("localhost"))
        || (url.scheme() == "http" && url.host_str() == Some("tauri.localhost"));
    #[cfg(debug_assertions)]
    let development_app = url.scheme() == "http"
        && matches!(url.host_str(), Some("127.0.0.1") | Some("localhost"))
        && url.port() == Some(1420);
    #[cfg(not(debug_assertions))]
    let development_app = false;

    packaged_app || development_app
}

fn main() {
    let app = tauri::Builder::default()
        .manage(engine::EngineManager::default())
        .invoke_handler(tauri::generate_handler![
            engine::start_engine,
            engine::send_engine_command,
            engine::configure_engine,
            engine::stage_openrouter_key,
            engine::commit_openrouter_key,
            engine::discard_openrouter_key_candidate,
            engine::stop_engine,
            credential_status,
            delete_openrouter_key,
            path_picker::pick_task_paths,
        ])
        .on_window_event(|window, event| {
            if matches!(event, tauri::WindowEvent::CloseRequested { .. }) {
                window
                    .app_handle()
                    .state::<engine::EngineManager>()
                    .shutdown(window.app_handle());
            }
        })
        .setup(|app| {
            tauri::WebviewWindowBuilder::new(
                app,
                "main",
                tauri::WebviewUrl::App("index.html".into()),
            )
            .title("Finn")
            .inner_size(1100.0, 760.0)
            .min_inner_size(760.0, 600.0)
            .on_navigation(navigation_allowed)
            .build()?;
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building Finn");

    app.run(|app, event| {
        if matches!(
            event,
            tauri::RunEvent::Exit | tauri::RunEvent::ExitRequested { .. }
        ) {
            app.state::<engine::EngineManager>().shutdown(app);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn navigation_stays_inside_packaged_or_local_development_app() {
        assert!(navigation_allowed(
            &"tauri://localhost/index.html".parse().unwrap()
        ));
        assert!(navigation_allowed(
            &"http://tauri.localhost/index.html".parse().unwrap()
        ));
        assert!(navigation_allowed(
            &"http://127.0.0.1:1420/".parse().unwrap()
        ));
        assert!(!navigation_allowed(
            &"https://openrouter.ai/".parse().unwrap()
        ));
        assert!(!navigation_allowed(
            &"http://127.0.0.1:3000/".parse().unwrap()
        ));
    }
}
