use cranpose::AppLauncher;

fn main() -> std::process::ExitCode {
    cransweep::avoid_pipeline_cache_crash();
    cransweep::extend_path();
    env_logger::init();
    if std::env::args().any(|arg| arg == "--list") {
        cransweep::list::print();
        return std::process::ExitCode::SUCCESS;
    }
    AppLauncher::new()
        .with_title(cransweep::TITLE)
        .with_application_id(cransweep::APPLICATION_ID)
        .with_size(cransweep::WINDOW.0, cransweep::WINDOW.1)
        .run(cransweep::App);
}
