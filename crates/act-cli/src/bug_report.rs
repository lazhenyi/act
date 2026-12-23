//! `--bug-report` diagnostics for host, configuration, build, and Docker state.
//!
//! The report uses fixed-width 24-character key/value lines, Docker host and
//! socket probing, config-file lines expanded with `$VAR` lookups, Rust build
//! metadata, and Docker Engine fields from `/info`. The report is printed
//! before a Docker connection error is returned.

use act_container::socket::{COMMON_SOCKET_LOCATIONS, expand_env};
use act_container::{BollardRuntime, HostInfo};
use act_core::config::args_file::read_args_file;
use act_core::config::paths::{PlatformOs, config_home_dir, config_locations, user_home_dir};

use crate::error::CliError;

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn field(key: &str, value: impl AsRef<str>) -> String {
    let value = value.as_ref();
    format!("{key:<24}{value}\n")
}

// Maps the target platform to the report's operating-system name: windows,
// linux, or darwin.
fn goos() -> &'static str {
    if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "macos") {
        "darwin"
    } else {
        "linux"
    }
}

fn goarch() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        "x86" => "386",
        "arm" => "arm",
        other => other,
    }
}

fn docker_host_line(lookup: &dyn Fn(&str) -> Option<String>) -> String {
    match lookup("DOCKER_HOST") {
        None => "DOCKER_HOST environment variable is not set".to_owned(),
        Some(value) if value.is_empty() => "DOCKER_HOST environment variable is empty.".to_owned(),
        Some(value) => value,
    }
}

fn sockets_section(lookup: &dyn Fn(&str) -> Option<String>) -> String {
    let mut out = String::from("Sockets found:\n");
    for template in COMMON_SOCKET_LOCATIONS {
        let expanded = expand_env(template, &|key: &str| lookup(key));
        if std::fs::symlink_metadata(&expanded).is_err() {
            continue;
        }
        if std::fs::metadata(&expanded).is_err() {
            out.push_str(&format!("\t{template}(broken)\n"));
        } else {
            out.push_str(&format!("\t{template}\n"));
        }
    }
    out
}

fn config_files_section(
    locations: &[std::path::PathBuf],
    lookup: &dyn Fn(&str) -> Option<String>,
) -> String {
    let mut out = field("Config files:", "");
    for location in locations {
        let Ok(content) = std::fs::read_to_string(location) else {
            continue;
        };
        let args = read_args_file(&content, false, lookup);
        if args.is_empty() {
            continue;
        }
        out.push_str(&format!("\t{}:\n", location.display()));
        for line in args {
            out.push_str(&format!("\t\t{line}\n"));
        }
    }
    out
}

fn build_info_section() -> String {
    let profile = if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    };
    let mut out = String::from("Build info:\n");
    out.push_str(&field("\tRust package:", env!("CARGO_PKG_NAME")));
    out.push_str(&field("\tCrate version:", VERSION));
    out.push_str(&field("\tTarget OS:", goos()));
    out.push_str(&field("\tTarget arch:", goarch()));
    out.push_str(&field("\tProfile:", profile));
    out
}

fn docker_engine_section(info: &HostInfo) -> String {
    let mut out = String::from("Docker Engine:\n");
    out.push_str(&field("\tEngine version:", &info.server_version));
    out.push_str(&field("\tEngine runtime:", &info.default_runtime));
    out.push_str(&field("\tCgroup version:", &info.cgroup_version));
    out.push_str(&field("\tCgroup driver:", &info.cgroup_driver));
    out.push_str(&field("\tStorage driver:", &info.storage_driver));
    out.push_str(&field("\tRegistry URI:", &info.registry_uri));
    out.push_str(&field("\tOS:", &info.operating_system));
    out.push_str(&field("\tOS type:", &info.os_type));
    out.push_str(&field("\tOS version:", &info.os_version));
    out.push_str(&field("\tOS arch:", &info.architecture));
    out.push_str(&field("\tOS kernel:", &info.kernel_version));
    out.push_str(&field("\tOS CPU:", info.ncpus.to_string()));
    out.push_str(&field(
        "\tOS memory:",
        format!("{} MB", info.memory_total / 1024 / 1024),
    ));
    out.push_str("\tSecurity options:\n");
    for option in &info.security_options {
        out.push_str(&format!("\t\t{option}\n"));
    }
    out
}

fn head_report(lookup: &dyn Fn(&str) -> Option<String>) -> String {
    let home = user_home_dir(PlatformOs::CURRENT, lookup).unwrap_or_default();
    let config_home = config_home_dir(PlatformOs::CURRENT, &home, lookup);
    let locations = config_locations(&home, Some(&config_home));
    let ncpu = std::thread::available_parallelism()
        .map(|value| value.get())
        .unwrap_or(1);
    let mut report = String::new();
    report.push_str(&field("act version:", VERSION));
    report.push_str(&field("GOOS:", goos()));
    report.push_str(&field("GOARCH:", goarch()));
    report.push_str(&field("NumCPU:", ncpu.to_string()));
    report.push_str(&field("Docker host:", docker_host_line(lookup)));
    report.push_str(&sockets_section(lookup));
    report.push_str(&config_files_section(&locations, lookup));
    report.push_str(&build_info_section());
    report
}

fn docker_host_uri(lookup: &dyn Fn(&str) -> Option<String>) -> String {
    if let Some(host) = lookup("DOCKER_HOST").filter(|value| !value.is_empty()) {
        return host;
    }
    if cfg!(windows) {
        "npipe:////./pipe/docker_engine".to_owned()
    } else {
        "unix:///var/run/docker.sock".to_owned()
    }
}

fn go_style_docker_error(uri: &str) -> String {
    if cfg!(windows) && uri == "npipe:////./pipe/docker_engine" {
        return "failed to connect to the docker API at npipe:////./pipe/docker_engine; check if the path is correct and if the daemon is running: open //./pipe/docker_engine: The system cannot find the file specified.".to_owned();
    }
    if let Some(path) = uri.strip_prefix("unix://") {
        return format!(
            "failed to connect to the docker API at {uri}; check if the path is correct and if the daemon is running: dial unix {path}: connect: no such file or directory"
        );
    }
    format!(
        "failed to connect to the docker API at {uri}; check if the path is correct and if the daemon is running"
    )
}

fn fetch_host_info(uri: &str) -> Result<HostInfo, String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| error.to_string())?;
    runtime.block_on(async {
        let client = BollardRuntime::connect(uri, std::time::Duration::from_secs(10))
            .map_err(|error| error.to_string())?;
        client.host_info().await.map_err(|error| error.to_string())
    })
}

/// Executes `--bug-report`, printing the report and returning a Docker error
/// when the daemon is unreachable.
///
/// # Errors
///
/// Returns [`CliError::Message`] with the Docker connection diagnostic when
/// fetching host information fails, after printing the partial report.
pub(crate) fn run_bug_report() -> Result<(), CliError> {
    let lookup = |key: &str| std::env::var(key).ok();
    let report = head_report(&lookup);
    let uri = docker_host_uri(&lookup);
    match fetch_host_info(&uri) {
        Ok(info) => {
            let full = format!("{report}{}", docker_engine_section(&info));
            println!("{full}");
            Ok(())
        }
        Err(_) => {
            println!("{report}");
            Err(CliError::Message(go_style_docker_error(&uri)))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        build_info_section, config_files_section, docker_engine_section, field, goarch, goos,
        head_report,
    };
    use act_container::HostInfo;

    #[test]
    fn field_width_matches_go_sprintf() {
        assert_eq!(
            field("act version:", "0.2.91"),
            "act version:            0.2.91\n"
        );
        assert_eq!(field("\tOS CPU:", "4"), "\tOS CPU:                4\n");
    }

    #[test]
    fn docker_engine_section_lists_all_go_fields() {
        let info = HostInfo {
            server_version: "27.1.1".to_owned(),
            default_runtime: "runc".to_owned(),
            cgroup_version: "2".to_owned(),
            cgroup_driver: "systemd".to_owned(),
            storage_driver: "overlay2".to_owned(),
            registry_uri: "https://index.docker.io/v1/".to_owned(),
            operating_system: "Docker Desktop".to_owned(),
            os_type: "linux".to_owned(),
            os_version: "1.0".to_owned(),
            architecture: "x86_64".to_owned(),
            kernel_version: "6.0".to_owned(),
            ncpus: 4,
            memory_total: 8 * 1024 * 1024 * 1024,
            security_options: vec!["seccomp".to_owned(), "apparmor".to_owned()],
        };
        let section = docker_engine_section(&info);
        assert_eq!(
            section,
            concat!(
                "Docker Engine:\n",
                "\tEngine version:        27.1.1\n",
                "\tEngine runtime:        runc\n",
                "\tCgroup version:        2\n",
                "\tCgroup driver:         systemd\n",
                "\tStorage driver:        overlay2\n",
                "\tRegistry URI:          https://index.docker.io/v1/\n",
                "\tOS:                    Docker Desktop\n",
                "\tOS type:               linux\n",
                "\tOS version:            1.0\n",
                "\tOS arch:               x86_64\n",
                "\tOS kernel:             6.0\n",
                "\tOS CPU:                4\n",
                "\tOS memory:             8192 MB\n",
                "\tSecurity options:\n",
                "\t\tseccomp\n",
                "\t\tapparmor\n",
            )
        );
    }

    #[test]
    fn head_report_handles_docker_host_states_and_config_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = dir.path().join("actrc");
        std::fs::write(&config, "--verbose\n--env FOO=$TEST_VALUE\n").expect("write");
        let locations = vec![config.clone()];
        let env: std::collections::HashMap<&str, &str> = [("TEST_VALUE", "expanded")].into();
        let lookup = |key: &str| env.get(key).map(|value| (*value).to_owned());
        let section = config_files_section(&locations, &lookup);
        assert!(section.contains(&format!("\t{}:\n", config.display())));
        assert!(section.contains("\t\t--env FOO=expanded\n"));

        let unset = |_key: &str| None;
        let report = head_report(&unset);
        assert!(report.starts_with("act version:            0.2.91\n"));
        assert!(report.contains(&format!("GOOS:                   {}\n", goos())));
        assert!(report.contains(&format!("GOARCH:                 {}\n", goarch())));
        assert!(
            report
                .contains("Docker host:            DOCKER_HOST environment variable is not set\n")
        );
        let sockets = report
            .find("Sockets found:\n")
            .expect("report includes sockets section");
        let config = report
            .find("Config files:")
            .expect("report includes config files section");
        assert!(sockets < config);
        assert!(report.contains("Build info:\n"));
        assert!(build_info_section().contains("Rust package:"));
    }
}
