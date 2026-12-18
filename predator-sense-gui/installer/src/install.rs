use crate::constants::{app, binary, command, installer as defaults, mode, path, service, timing};
use crate::i18n::{self, Language, Message};
use crate::process::{
    command_exists, copy_dir, copy_file, output, process_running, run, run_quiet,
    terminate_legacy_process, terminate_process,
};
use crate::AppResult;
use predator_sense_protocol::dmi;
use predator_sense_protocol::helper::Action as HelperAction;
use predator_sense_protocol::installer as cli;
use std::collections::BTreeSet;
use std::ffi::{CStr, CString, OsStr, OsString};
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, Write};
use std::mem::MaybeUninit;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::ptr;
use std::thread;
use std::time::{Duration, Instant};

const GUI_MANIFEST: &str = "Cargo.toml";
const GUI_RELEASE_DIR_RELATIVE: &str = "target/release";
const KERNEL_DIR: &str = "kernel";
const KERNEL_BUILD_DIR: &str = "build";
const KERNEL_EXTRA_DIR: &str = "extra";
const KERNEL_CONFIG_FILE: &str = ".config";
const KERNEL_PKGBASE_FILE: &str = "pkgbase";
const RESOURCES_DIR: &str = "resources";
const PREFERRED_ICON: &str = "logo-128.png";
const FALLBACK_ICON: &str = "logo.jpeg";
const USER_SYSTEMD_DIR: &str = ".config/systemd/user";
const USER_AUTOSTART_DIR: &str = ".config/autostart";
const LEGACY_HOTKEY_ENTRY: &str = "predator-sense-hotkey.desktop";
const LEGACY_HOTKEY_PROCESS: &str = "hotkey-daemon";
const LEGACY_TRAY_PROCESS: &str = "tray_helper";
const MODULE_NAME: &str = "facer";
const ACER_WMI_MODULE_NAME: &str = "acer_wmi";
const ACER_WMI_BATTERY_MODULE_NAME: &str = "acer-wmi-battery";
const ACPI_EC_MODULE_NAME: &str = "acpi_ec";
const DKMS_VERSION: &str = "0.2";
const LINUWU_MODULE_NAME: &str = "linuwu_sense";
const LINUWU_DKMS_NAMES: [&str; 2] = ["linuwu-sense", "linuwu_sense"];
const SOURCE_REPOSITORY: &str = "https://github.com/cleyton1986/predator-sense";
const RUSTUP_BASE_URL: &str = "https://static.rust-lang.org/rustup/dist";
const RELEASE_TEMP_PREFIX: &str = "predator-sense-release-v";
const RUSTUP_TEMP_NAME: &str = "predator-sense-rustup-init";
const FILE_SEPARATOR_WIDTH: usize = 48;
const PROGRESS_WIDTH: usize = 40;
const MAX_PROJECT_ANCESTORS: usize = 8;
const BOOT_UNIT_ENABLE_ARGUMENTS: [&str; 2] = ["enable", path::BOOT_UNIT_NAME];
const RUST_TOOL_CANONICAL_PATH: &str = path::INSTALLER;
const RUST_TOOL_ALIAS_PATHS: [&str; 3] = [path::HELPER, path::HOTKEY, path::TRAY];
const RUST_TOOL_PROCESSES_TO_STOP: [&str; 3] = [path::HELPER, path::HOTKEY, path::TRAY];
const NSS_BUFFER_MIN_BYTES: usize = 1_024;
const NSS_BUFFER_MAX_BYTES: usize = 1_048_576;

const RESET: &str = "\x1b[0m";
const BOLD: &str = "\x1b[1m";
const DIM: &str = "\x1b[2m";
const CYAN: &str = "\x1b[36m";
const GREEN: &str = "\x1b[32m";
const RED: &str = "\x1b[31m";
const YELLOW: &str = "\x1b[33m";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ModuleLoadPolicy {
    Required,
    Optional,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct KernelModuleLoad {
    name: &'static str,
    policy: ModuleLoadPolicy,
    /// Whether the module belongs in the static modules-load file.
    ///
    /// Separate from `policy`, which only governs the install-time probe.
    /// modules-load.d has no notion of an optional entry: every name there is
    /// probed unconditionally at every boot, so a module that does not apply to
    /// this machine leaves systemd-modules-load reporting a failure forever.
    /// Modules that autoload from hardware, or that only exist on some vendors,
    /// are loaded on demand instead.
    persist_at_boot: bool,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct MulticallInstallOutcome {
    hard_linked_aliases: usize,
    copied_aliases: usize,
}

impl KernelModuleLoad {
    const fn required(name: &'static str) -> Self {
        Self {
            name,
            policy: ModuleLoadPolicy::Required,
            persist_at_boot: true,
        }
    }

    /// Probed once at install time, never written to modules-load.d.
    const fn on_demand(name: &'static str) -> Self {
        Self {
            name,
            policy: ModuleLoadPolicy::Optional,
            persist_at_boot: false,
        }
    }

    /// `intel_tcc_cooling` only binds on Intel CPUs. Probing it elsewhere just
    /// prints "could not insert ... No such device" (issue #114).
    fn skip_on_this_cpu(self, intel: bool) -> bool {
        !intel && self.name == predator_sense_protocol::temp_limit::KERNEL_MODULE
    }

    const fn optional(name: &'static str) -> Self {
        Self {
            name,
            persist_at_boot: true,
            policy: ModuleLoadPolicy::Optional,
        }
    }
}

const KERNEL_MODULE_LOAD_PLAN: [KernelModuleLoad; 8] = [
    KernelModuleLoad::required("wmi"),
    KernelModuleLoad::required("sparse-keymap"),
    KernelModuleLoad::required("video"),
    KernelModuleLoad::required("platform_profile"),
    KernelModuleLoad::required(MODULE_NAME),
    KernelModuleLoad::optional(ACER_WMI_BATTERY_MODULE_NAME),
    KernelModuleLoad::optional(ACPI_EC_MODULE_NAME),
    // Publishes the TCC offset as a cooling device. Intel-only, and it
    // autoloads from a CPU modalias where the kernel knows the part, so it is
    // probed once here and never forced at boot: on AMD or a kernel without it,
    // a static entry would fail the modules-load service on every boot for a
    // feature the machine simply does not have.
    KernelModuleLoad::on_demand(predator_sense_protocol::temp_limit::KERNEL_MODULE),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InstallerCommand {
    Interactive,
    Install,
    Uninstall,
    ReloadModule,
    Status,
    Help,
    Version,
}

impl InstallerCommand {
    fn parse(args: &[String]) -> AppResult<Self> {
        match args {
            [] => Ok(Self::Interactive),
            [argument] if argument == cli::INSTALL_ARGUMENT => Ok(Self::Install),
            [argument] if argument == cli::UNINSTALL_ARGUMENT => Ok(Self::Uninstall),
            [argument] if argument == cli::RELOAD_MODULE_ARGUMENT => Ok(Self::ReloadModule),
            [argument] if argument == cli::STATUS_ARGUMENT => Ok(Self::Status),
            [argument]
                if matches!(
                    argument.as_str(),
                    cli::HELP_ARGUMENT | cli::HELP_SHORT_ARGUMENT
                ) =>
            {
                Ok(Self::Help)
            }
            [argument]
                if matches!(
                    argument.as_str(),
                    cli::VERSION_ARGUMENT | cli::VERSION_SHORT_ARGUMENT
                ) =>
            {
                Ok(Self::Version)
            }
            _ => Err(format!(
                "argumentos inválidos: {}\nUse --help para ver as opções.",
                args.join(" ")
            )),
        }
    }

    const fn needs_root(self) -> bool {
        matches!(
            self,
            Self::Interactive | Self::Install | Self::Uninstall | Self::ReloadModule
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MenuChoice {
    Exit,
    Install,
    Uninstall,
    Reinstall,
    ReloadModule,
    Status,
    OpenApplication,
}

impl MenuChoice {
    fn parse(value: &str) -> Option<Self> {
        match value.trim() {
            "" | "0" => Some(Self::Exit),
            "1" => Some(Self::Install),
            "2" => Some(Self::Uninstall),
            "3" => Some(Self::Reinstall),
            "4" => Some(Self::ReloadModule),
            "5" => Some(Self::Status),
            "6" => Some(Self::OpenApplication),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PackageManager {
    Dnf,
    Pacman,
    Apt,
    Zypper,
}

impl PackageManager {
    fn detect() -> AppResult<Self> {
        // Fedora exposes an apt compatibility wrapper, so native managers must be checked first.
        if command_exists(command::DNF) {
            Ok(Self::Dnf)
        } else if command_exists(command::PACMAN) {
            Ok(Self::Pacman)
        } else if command_exists(command::APT_GET) {
            Ok(Self::Apt)
        } else if command_exists(command::ZYPPER) {
            Ok(Self::Zypper)
        } else {
            Err("gerenciador de pacotes não detectado (apt/dnf/pacman/zypper)".into())
        }
    }
}

/// Adds APT's native, bounded package-manager lock wait. Other failures still
/// return immediately instead of being retried as though they were lock races.
fn apt_arguments<I, S>(args: I) -> Vec<OsString>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let mut arguments = vec![
        OsString::from(defaults::APT_CONFIG_OPTION),
        OsString::from(format!(
            "{}={}",
            defaults::APT_LOCK_TIMEOUT_KEY,
            defaults::APT_LOCK_TIMEOUT_SECS
        )),
    ];
    arguments.extend(
        args.into_iter()
            .map(|argument| argument.as_ref().to_os_string()),
    );
    arguments
}

fn run_apt<I, S>(args: I) -> AppResult
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    run(command::APT_GET, apt_arguments(args))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InstallStage {
    Dependencies,
    Headers,
    Release,
    RustToolchain,
    BuildApplication,
    ApplicationFiles,
    Icon,
    RustTools,
    Permissions,
    DesktopEntry,
    HotkeyService,
    KernelModule,
    KeyboardHwdbFix,
}

const INSTALL_STAGES: [InstallStage; 13] = [
    InstallStage::Dependencies,
    InstallStage::Headers,
    InstallStage::Release,
    InstallStage::RustToolchain,
    InstallStage::BuildApplication,
    InstallStage::ApplicationFiles,
    InstallStage::Icon,
    InstallStage::RustTools,
    InstallStage::Permissions,
    InstallStage::DesktopEntry,
    InstallStage::HotkeyService,
    InstallStage::KernelModule,
    InstallStage::KeyboardHwdbFix,
];

impl InstallStage {
    const fn message(self) -> Message {
        match self {
            Self::Dependencies => Message::StepDependencies,
            Self::Headers => Message::StepHeaders,
            Self::Release => Message::StepRelease,
            Self::RustToolchain => Message::StepRust,
            Self::BuildApplication => Message::StepCompile,
            Self::ApplicationFiles => Message::StepFiles,
            Self::Icon => Message::StepIcon,
            Self::RustTools => Message::StepTools,
            Self::Permissions => Message::StepPermissions,
            Self::DesktopEntry => Message::StepDesktop,
            Self::HotkeyService => Message::StepHotkey,
            Self::KernelModule => Message::StepModule,
            Self::KeyboardHwdbFix => Message::StepKeyboardHwdb,
        }
    }

    fn execute(self, installer: &mut Installer) -> AppResult {
        match self {
            Self::Dependencies => installer.install_dependencies(),
            Self::Headers => installer.install_kernel_headers(),
            Self::Release => installer.prepare_release_assets(),
            Self::RustToolchain => installer.install_rust(),
            Self::BuildApplication => installer.build_application(),
            Self::ApplicationFiles => installer.install_application_files(),
            Self::Icon => installer.install_icon(),
            Self::RustTools => installer.install_rust_tools(),
            Self::Permissions => installer.install_permissions(),
            Self::DesktopEntry => installer.install_desktop_entry(),
            Self::HotkeyService => installer.install_hotkey_service(),
            Self::KernelModule => installer.install_kernel_module(),
            Self::KeyboardHwdbFix => installer.install_keyboard_hwdb_fix(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct UserContext {
    name: String,
    home: PathBuf,
    uid: u32,
}

impl UserContext {
    fn detect() -> AppResult<Self> {
        let requested_name = std::env::var("SUDO_USER")
            .ok()
            .filter(|name| name != "root")
            .or_else(|| std::env::var("LOGNAME").ok().filter(|name| name != "root"));
        let requested_uid = std::env::var("PKEXEC_UID")
            .or_else(|_| std::env::var("SUDO_UID"))
            .ok()
            .and_then(|value| value.parse::<u32>().ok());

        if let Some(name) = requested_name {
            if let Some(user) = lookup_user_by_name(&name)? {
                return Ok(user);
            }
        }
        if let Some(uid) = requested_uid {
            if let Some(user) = lookup_user_by_uid(uid)? {
                return Ok(user);
            }
        }
        lookup_user_by_uid(defaults::DEFAULT_DESKTOP_USER_UID)?
            .ok_or_else(|| "não foi possível identificar o usuário da sessão".to_string())
    }

    fn runtime_dir(&self) -> PathBuf {
        Path::new(path::RUNTIME_USER_DIR).join(self.uid.to_string())
    }
}

fn lookup_user_by_name(name: &str) -> AppResult<Option<UserContext>> {
    let name =
        CString::new(name).map_err(|_| "nome de usuário inválido para consulta NSS".to_string())?;
    lookup_user_with_nss("nome", |entry, buffer, buffer_len, result| {
        // SAFETY: all pointers refer to live storage owned by lookup_user_with_nss, and the
        // NUL-terminated user name remains alive for the duration of the lookup.
        unsafe { libc::getpwnam_r(name.as_ptr(), entry, buffer, buffer_len, result) }
    })
}

fn lookup_user_by_uid(uid: u32) -> AppResult<Option<UserContext>> {
    lookup_user_with_nss("UID", |entry, buffer, buffer_len, result| {
        // SAFETY: all pointers refer to live storage owned by lookup_user_with_nss.
        unsafe { libc::getpwuid_r(uid, entry, buffer, buffer_len, result) }
    })
}

fn lookup_user_with_nss(
    lookup_key: &str,
    mut lookup: impl FnMut(
        *mut libc::passwd,
        *mut libc::c_char,
        usize,
        *mut *mut libc::passwd,
    ) -> libc::c_int,
) -> AppResult<Option<UserContext>> {
    let mut buffer_len = initial_nss_buffer_size();
    loop {
        let mut entry = MaybeUninit::<libc::passwd>::zeroed();
        let mut result = ptr::null_mut();
        let mut buffer = vec![0 as libc::c_char; buffer_len];
        let status = lookup(
            entry.as_mut_ptr(),
            buffer.as_mut_ptr(),
            buffer.len(),
            &mut result,
        );

        if status == 0 {
            return if result.is_null() {
                Ok(None)
            } else {
                // SAFETY: a successful NSS lookup returned a pointer to the initialized entry,
                // whose string fields remain backed by buffer until this conversion completes.
                user_context_from_passwd(unsafe { &*result }).map(Some)
            };
        }
        if status == libc::ERANGE && buffer_len < NSS_BUFFER_MAX_BYTES {
            buffer_len = buffer_len.saturating_mul(2).min(NSS_BUFFER_MAX_BYTES);
            continue;
        }
        return Err(format!(
            "falha na consulta NSS por {lookup_key}: {}",
            io::Error::from_raw_os_error(status)
        ));
    }
}

fn initial_nss_buffer_size() -> usize {
    // SAFETY: sysconf has no pointer arguments or caller-managed invariants.
    let recommended = unsafe { libc::sysconf(libc::_SC_GETPW_R_SIZE_MAX) };
    if recommended > 0 {
        usize::try_from(recommended)
            .unwrap_or(NSS_BUFFER_MAX_BYTES)
            .clamp(NSS_BUFFER_MIN_BYTES, NSS_BUFFER_MAX_BYTES)
    } else {
        NSS_BUFFER_MIN_BYTES
    }
}

fn user_context_from_passwd(entry: &libc::passwd) -> AppResult<UserContext> {
    if entry.pw_name.is_null() || entry.pw_dir.is_null() {
        return Err("consulta NSS retornou um registro de usuário incompleto".into());
    }
    // SAFETY: getpwnam_r/getpwuid_r returned NUL-terminated strings backed by their live buffer.
    let name = unsafe { CStr::from_ptr(entry.pw_name) }
        .to_str()
        .map_err(|_| "consulta NSS retornou um nome de usuário inválido".to_string())?
        .to_owned();
    // SAFETY: same lifetime and NUL-termination guarantee as pw_name above.
    let home = PathBuf::from(OsStr::from_bytes(unsafe {
        CStr::from_ptr(entry.pw_dir).to_bytes()
    }));
    if name.is_empty() || home.as_os_str().is_empty() {
        return Err("consulta NSS retornou um registro de usuário incompleto".into());
    }
    Ok(UserContext {
        name,
        home,
        uid: entry.pw_uid,
    })
}

#[derive(Debug)]
struct Installer {
    language: Language,
    user: UserContext,
    gui_dir: Option<PathBuf>,
    /// The private directory `prepare_release_assets` downloaded the release
    /// into, removed when the install ends ([`Self::remove_release_dir`]).
    release_dir: Option<PathBuf>,
}

pub(crate) fn entrypoint(args: &[String]) -> AppResult {
    let command = InstallerCommand::parse(args)?;
    if command == InstallerCommand::Help {
        print_help();
        return Ok(());
    }
    if command == InstallerCommand::Version {
        println!("{} {}", binary::INSTALLER, app::VERSION);
        return Ok(());
    }
    // SAFETY: geteuid has no preconditions.
    if command.needs_root() && unsafe { libc::geteuid() } != 0 {
        return Err(i18n::text(Language::detect(), Message::RunAsRoot).into());
    }

    let mut installer = Installer::new()?;
    match command {
        InstallerCommand::Interactive => installer.main_menu(),
        InstallerCommand::Install => installer.full_install(false),
        InstallerCommand::Uninstall => installer.uninstall(false),
        InstallerCommand::ReloadModule => installer.reload_module(),
        InstallerCommand::Status => {
            installer.show_status(false);
            Ok(())
        }
        InstallerCommand::Help | InstallerCommand::Version => Ok(()),
    }
}

fn print_help() {
    println!(
        "{name} {version}\n\n\
         Usage: {name} [OPTION]\n\n\
           --install      install or upgrade Predator Sense\n\
           --uninstall    remove Predator Sense\n\
           --reload-module rebuild and reload the registered kernel module\n\
           --status       print component status (root not required)\n\
           --version      print version\n\
           --help         print this help\n\n\
         With no option, opens the interactive menu.",
        name = binary::INSTALLER,
        version = app::VERSION,
    );
}

impl Installer {
    fn new() -> AppResult<Self> {
        Ok(Self {
            language: Language::detect(),
            user: UserContext::detect()?,
            gui_dir: detect_gui_dir(),
            release_dir: None,
        })
    }

    fn text(&self, message: Message) -> &'static str {
        i18n::text(self.language, message)
    }

    /// Waits for the apt/dpkg locks to come free, up to the same bound apt's own
    /// wait uses, and fails with a clear message when they do not. Run before
    /// anything is removed: a reinstall that uninstalls first and then finds
    /// `apt-get update` locked out would leave the app gone. Other package
    /// managers are not checked here.
    fn ensure_package_manager_free(&self) -> AppResult {
        if !matches!(PackageManager::detect(), Ok(PackageManager::Apt)) {
            return Ok(());
        }
        let mut announced = false;
        let held = wait_until_stopped(
            Duration::from_secs(defaults::APT_LOCK_TIMEOUT_SECS),
            APT_LOCK_POLL,
            || {
                let held = held_apt_locks();
                if !held.is_empty() && !announced {
                    announced = true;
                    println!(
                        "  {YELLOW}aviso: apt/dpkg está em uso por outro processo, aguardando até {}s...{RESET}",
                        defaults::APT_LOCK_TIMEOUT_SECS
                    );
                }
                held
            },
            thread::sleep,
        );
        if held.is_empty() {
            Ok(())
        } else {
            Err(package_manager_busy_message(&held))
        }
    }

    fn full_install(&mut self, interactive: bool) -> AppResult {
        self.ensure_package_manager_free()?;
        self.draw_header();
        println!("  {BOLD}{}{RESET}\n", self.text(Message::InstallTitle));
        for (index, stage) in INSTALL_STAGES.iter().copied().enumerate() {
            let percent = index * defaults::COMPLETE_PERCENT / INSTALL_STAGES.len();
            println!(
                "  {} {CYAN}{percent}%{RESET}  {}",
                render_bar(percent),
                self.text(stage.message())
            );
            let started = Instant::now();
            match stage.execute(self) {
                Ok(()) => println!(
                    "    {GREEN}✓ OK{RESET} {DIM}({:?}){RESET}",
                    started.elapsed()
                ),
                Err(error) => {
                    self.remove_release_dir();
                    println!("    {RED}✗ {error}{RESET}");
                    println!("\n  {YELLOW}{}{RESET}", self.text(Message::DoneWithErrors));
                    if interactive {
                        self.press_enter();
                    }
                    return Err(error);
                }
            }
        }
        self.remove_release_dir();
        println!(
            "\n  {} {CYAN}{}%{RESET}",
            render_bar(defaults::COMPLETE_PERCENT),
            defaults::COMPLETE_PERCENT
        );
        println!(
            "\n  {GREEN}{BOLD}✓ {}{RESET}",
            self.text(Message::InstallSuccess)
        );
        println!("  {}:", self.text(Message::OpenWith));
        println!("    {CYAN}►{RESET} {}", self.text(Message::KeyHint));
        println!("    {CYAN}►{RESET} {}", self.text(Message::MenuHint));
        println!("    {CYAN}►{RESET} {}", self.text(Message::TerminalHint));
        println!(
            "\n  {YELLOW}{}{RESET}",
            self.text(Message::InputGroupRelog)
        );
        if interactive {
            self.press_enter();
        }
        Ok(())
    }

    fn main_menu(&mut self) -> AppResult {
        loop {
            self.draw_header();
            self.draw_status_line();
            println!("\n  {BOLD}{}{RESET}", self.text(Message::MenuTitle));
            println!("  {DIM}{}{RESET}\n", "─".repeat(FILE_SEPARATOR_WIDTH));
            let options = [
                Message::FullInstall,
                Message::Uninstall,
                Message::Reinstall,
                Message::ReloadModule,
                Message::ViewStatus,
                Message::OpenApplication,
            ];
            for (index, message) in options.iter().enumerate() {
                println!(
                    "    {CYAN}{BOLD}[{}]{RESET}  {}",
                    index + 1,
                    self.text(*message)
                );
            }
            println!("\n    {DIM}{BOLD}[0]{RESET}  {}", self.text(Message::Exit));
            print!("\n  {CYAN}►{RESET} {}: ", self.text(Message::Choice));
            io::stdout().flush().map_err(|error| error.to_string())?;
            let input = read_line()?;
            let Some(choice) = MenuChoice::parse(&input) else {
                continue;
            };
            match choice {
                MenuChoice::Exit => return Ok(()),
                MenuChoice::Install => self.full_install(true)?,
                MenuChoice::Uninstall => {
                    if self.confirm(Message::ConfirmUninstall)? {
                        self.uninstall(true)?;
                    }
                }
                MenuChoice::Reinstall => {
                    if self.confirm(Message::ConfirmReinstall)? {
                        // Before the removal, so a busy apt cannot leave the app gone.
                        self.ensure_package_manager_free()?;
                        self.uninstall(false)?;
                        self.full_install(true)?;
                    }
                }
                MenuChoice::ReloadModule => {
                    self.reload_module()?;
                    self.press_enter();
                }
                MenuChoice::Status => {
                    self.show_status(true);
                }
                MenuChoice::OpenApplication => {
                    self.run_as_user(path::APPLICATION, std::iter::empty::<&str>(), None)?;
                }
            }
        }
    }

    fn draw_header(&self) {
        print!("\x1b[H\x1b[2J");
        println!("\n  {CYAN}{BOLD}P R E D A T O R   S E N S E{RESET}");
        println!(
            "  {DIM}{} • v{}{RESET}\n",
            self.text(Message::ForLinux),
            app::VERSION
        );
    }

    fn draw_status_line(&self) {
        print!("  {DIM}Status:{RESET} ");
        print_boolean_status(
            self.is_installed(),
            self.text(Message::Installed),
            self.text(Message::NotInstalled),
        );
        print!("  │  ");
        print_boolean_status(
            is_module_loaded(MODULE_NAME),
            self.text(Message::ModuleActive),
            self.text(Message::ModuleInactive),
        );
        print!("  │  ");
        print_boolean_status(
            self.is_hotkey_active(),
            self.text(Message::HotkeyActive),
            self.text(Message::HotkeyInactive),
        );
        println!();
    }

    fn confirm(&self, message: Message) -> AppResult<bool> {
        self.draw_header();
        print!("  {YELLOW}{}{RESET}", self.text(message));
        io::stdout().flush().map_err(|error| error.to_string())?;
        Ok(read_line()?
            .trim()
            .eq_ignore_ascii_case(self.text(Message::ConfirmYes)))
    }

    fn press_enter(&self) {
        print!("\n  {DIM}{}{RESET}", self.text(Message::PressEnter));
        let _ = io::stdout().flush();
        let _ = read_line();
    }
}

fn read_line() -> AppResult<String> {
    let mut value = String::new();
    io::stdin()
        .lock()
        .read_line(&mut value)
        .map_err(|error| format!("falha ao ler entrada: {error}"))?;
    Ok(value)
}

fn render_bar(percent: usize) -> String {
    let filled = percent * PROGRESS_WIDTH / defaults::COMPLETE_PERCENT;
    format!(
        "{CYAN}[{}{}]{RESET}",
        "█".repeat(filled),
        "░".repeat(PROGRESS_WIDTH - filled)
    )
}

fn print_boolean_status(value: bool, yes: &str, no: &str) {
    if value {
        print!("{GREEN}● {yes}{RESET}");
    } else {
        print!("{YELLOW}● {no}{RESET}");
    }
}

fn detect_gui_dir() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(executable) = std::env::current_exe() {
        candidates.extend(
            executable
                .ancestors()
                .take(MAX_PROJECT_ANCESTORS)
                .map(Path::to_path_buf),
        );
    }
    if let Ok(current) = std::env::current_dir() {
        candidates.extend(
            current
                .ancestors()
                .take(MAX_PROJECT_ANCESTORS)
                .map(Path::to_path_buf),
        );
    }
    detect_gui_dir_from_candidates(candidates)
}

fn detect_gui_dir_from_candidates(
    candidates: impl IntoIterator<Item = PathBuf>,
) -> Option<PathBuf> {
    candidates
        .into_iter()
        .find(|candidate| is_complete_gui_source(candidate))
}

fn is_complete_gui_source(candidate: &Path) -> bool {
    candidate.join(GUI_MANIFEST).is_file() && has_kernel_source(candidate)
}

fn find_kernel_source_root(gui_dir: Option<&Path>, installed_dir: &Path) -> Option<PathBuf> {
    gui_dir
        .filter(|candidate| has_kernel_source(candidate))
        .or_else(|| has_kernel_source(installed_dir).then_some(installed_dir))
        .map(Path::to_path_buf)
}

/// Asks `still_running` what has not exited yet, every `poll`, until the
/// answer is empty or `limit` has been waited in all, and returns the last
/// answer. Sleeps through `sleep`, so a test can run it on a clock of its
/// own; nothing running at the first look means no wait at all.
fn wait_until_stopped<T>(
    limit: Duration,
    poll: Duration,
    mut still_running: impl FnMut() -> Vec<T>,
    mut sleep: impl FnMut(Duration),
) -> Vec<T> {
    let mut waited = Duration::ZERO;
    loop {
        let running = still_running();
        if running.is_empty() || waited >= limit {
            return running;
        }
        let step = poll.min(limit - waited);
        sleep(step);
        waited += step;
    }
}

/// Locks that `apt-get update`/`install` take. dpkg and apt hold them with
/// POSIX record locks, so a probe has to ask fcntl, not flock.
const APT_LOCK_FILES: [&str; 3] = [
    "/var/lib/dpkg/lock-frontend",
    "/var/lib/apt/lists/lock",
    "/var/cache/apt/archives/lock",
];
const APT_LOCK_POLL: Duration = Duration::from_secs(3);

/// Whether another process holds a write lock on `path`. A file that cannot be
/// opened (missing, no permission) counts as free: the real command will then
/// report whatever is wrong with it.
fn lock_file_is_held(path: &Path) -> bool {
    let Ok(file) = OpenOptions::new().read(true).open(path) else {
        return false;
    };
    // SAFETY: flock is plain data, zeroed is a valid value for every field.
    let mut probe: libc::flock = unsafe { std::mem::zeroed() };
    probe.l_type = libc::F_RDLCK as _;
    probe.l_whence = libc::SEEK_SET as _;
    // SAFETY: the descriptor belongs to `file` and `probe` outlives the call.
    let result = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETLK, &mut probe) };
    result == 0 && i32::from(probe.l_type) != libc::F_UNLCK
}

fn held_apt_locks() -> Vec<PathBuf> {
    APT_LOCK_FILES
        .iter()
        .map(PathBuf::from)
        .filter(|path| lock_file_is_held(path))
        .collect()
}

fn package_manager_busy_message(held: &[PathBuf]) -> String {
    let names = held
        .iter()
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "o gerenciador de pacotes (apt/dpkg) está ocupado: {names}. \
         Aguarde a atualização automática terminar (ou feche o outro gerenciador de pacotes) \
         e rode a instalação de novo. Nada foi removido."
    )
}

fn gui_binary_path(gui: &Path) -> PathBuf {
    gui.join(GUI_RELEASE_DIR_RELATIVE).join(binary::APPLICATION)
}

fn has_kernel_source(gui: &Path) -> bool {
    gui.join(KERNEL_DIR)
        .join(format!("{MODULE_NAME}.c"))
        .is_file()
}

impl Installer {
    fn install_dependencies(&self) -> AppResult {
        match PackageManager::detect()? {
            PackageManager::Dnf => run(
                command::DNF,
                [
                    "install",
                    "-y",
                    "gtk4-devel",
                    "libadwaita-devel",
                    "pkg-config",
                    "gcc",
                    "make",
                    "dkms",
                    "curl",
                    "tar",
                    "sudo",
                ],
            ),
            PackageManager::Pacman => run(
                command::PACMAN,
                [
                    "-S",
                    "--noconfirm",
                    "--needed",
                    "gtk4",
                    "libadwaita",
                    "pkgconf",
                    "gcc",
                    "make",
                    "dkms",
                    "curl",
                    "tar",
                    "sudo",
                ],
            ),
            PackageManager::Zypper => run(
                command::ZYPPER,
                [
                    "--non-interactive",
                    "install",
                    "gtk4-devel",
                    "libadwaita-devel",
                    "pkgconf-pkg-config",
                    "gcc",
                    "make",
                    "dkms",
                    "curl",
                    "tar",
                    "sudo",
                ],
            ),
            PackageManager::Apt => {
                // A failed index refresh (mirror down, lock taken meanwhile)
                // is not worth aborting: the packages below install from the
                // cached index, and that command still fails if they cannot.
                if let Err(error) = run_apt(["update", "-qq"]) {
                    eprintln!(
                        "    {YELLOW}aviso: apt-get update falhou, seguindo com o índice atual: {error}{RESET}"
                    );
                }
                run_apt([
                    "install",
                    "-y",
                    "libgtk-4-dev",
                    "libadwaita-1-dev",
                    "pkg-config",
                    "build-essential",
                    "gcc",
                    "make",
                    "dkms",
                    "curl",
                    "tar",
                    "sudo",
                ])
            }
        }
    }

    fn opensuse_kernel_devel_package(release: &str) -> String {
        let flavor = release
            .rsplit_once('-')
            .map(|(_, flavor)| flavor)
            .unwrap_or("default");

        format!("kernel-{flavor}-devel")
    }

    fn install_kernel_headers(&self) -> AppResult {
        if has_kernel_headers() {
            return Ok(());
        }
        let release = kernel_release()?;
        match PackageManager::detect()? {
            PackageManager::Dnf => run(
                command::DNF,
                ["install", "-y", &format!("kernel-devel-{release}")],
            ),
            PackageManager::Apt => run_apt(["install", "-y", &format!("linux-headers-{release}")]),
            PackageManager::Pacman => {
                let pkgbase_path = Path::new(path::KERNEL_MODULES_DIR)
                    .join(&release)
                    .join(KERNEL_PKGBASE_FILE);
                let pkgbase = fs::read_to_string(pkgbase_path)
                    .map(|value| value.trim().to_string())
                    .unwrap_or_else(|_| "linux".into());
                let matching = format!("{pkgbase}-headers");
                if run_quiet(command::PACMAN, ["-Si", &matching]).is_ok() {
                    run(
                        command::PACMAN,
                        ["-S", "--noconfirm", "--needed", &matching],
                    )
                } else {
                    run(
                        command::PACMAN,
                        ["-S", "--noconfirm", "--needed", "linux-headers"],
                    )
                }
            }
            PackageManager::Zypper => {
                let package = Self::opensuse_kernel_devel_package(&release);
                run(
                    command::ZYPPER,
                    ["--non-interactive", "install", package.as_str()],
                )
            }
        }
    }

    fn prepare_release_assets(&mut self) -> AppResult {
        if self.gui_dir.is_some() {
            return Ok(());
        }
        // A directory of its own, made here and root's alone (0700): a
        // fixed name in the shared temp directory could be made first by
        // another user, who would then own the tree root downloads into and
        // runs from. Nothing in it runs as the user: a release brings its
        // binary, so neither the cargo build nor the Rust bootstrap runs.
        let base = private_temp_dir(
            &std::env::temp_dir(),
            &format!("{RELEASE_TEMP_PREFIX}{}", app::VERSION),
        )
        .map_err(|error| format!("falha ao criar diretório temporário: {error}"))?;
        self.release_dir = Some(base.clone());
        let result = self.download_release(&base);
        if result.is_err() {
            self.remove_release_dir();
        }
        result
    }

    /// Removes the release download directory, if there is one, and forgets
    /// a GUI directory inside it. At the end of an install, whether it
    /// succeeded or failed.
    fn remove_release_dir(&mut self) {
        let Some(base) = self.release_dir.take() else {
            return;
        };
        fs::remove_dir_all(&base).ok();
        if self
            .gui_dir
            .as_deref()
            .is_some_and(|gui| gui.starts_with(&base))
        {
            self.gui_dir = None;
        }
    }

    /// The release's sources and binary into `base`, from
    /// [`Self::prepare_release_assets`]; sets the GUI directory on success.
    fn download_release(&mut self, base: &Path) -> AppResult {
        let archive = base.join("source.tar.gz");
        let extracted_root = base.join("source");
        let gui = extracted_root
            .join(format!("predator-sense-{}", app::VERSION))
            .join("predator-sense-gui");
        let binary_path = gui_binary_path(&gui);
        fs::create_dir_all(
            binary_path
                .parent()
                .ok_or_else(|| "caminho de release inválido".to_string())?,
        )
        .map_err(|error| format!("falha ao criar {}: {error}", base.display()))?;

        let source_url = format!(
            "{SOURCE_REPOSITORY}/archive/refs/tags/v{}.tar.gz",
            app::VERSION
        );
        let binary_url = format!(
            "{SOURCE_REPOSITORY}/releases/download/v{}/{}",
            app::VERSION,
            binary::APPLICATION
        );
        run(
            command::CURL,
            [
                "--fail",
                "--location",
                "--output",
                archive.to_string_lossy().as_ref(),
                source_url.as_str(),
            ],
        )?;
        run(
            command::TAR,
            [
                "-xzf",
                archive.to_string_lossy().as_ref(),
                "-C",
                extracted_root.to_string_lossy().as_ref(),
            ],
        )?;
        fs::create_dir_all(binary_path.parent().unwrap()).map_err(|error| error.to_string())?;
        run(
            command::CURL,
            [
                "--fail",
                "--location",
                "--output",
                binary_path.to_string_lossy().as_ref(),
                binary_url.as_str(),
            ],
        )?;
        set_mode(&binary_path, mode::EXECUTABLE)?;
        if !has_kernel_source(&gui) || !binary_path.is_file() {
            return Err(format!(
                "release v{} incompleta após download",
                app::VERSION
            ));
        }
        self.gui_dir = Some(gui);
        Ok(())
    }

    fn install_rust(&self) -> AppResult {
        if self.has_rust() || self.prebuilt_application().is_some() {
            return Ok(());
        }
        let target = rustup_target().ok_or_else(|| {
            format!(
                "arquitetura {} não suportada pelo bootstrap Rust",
                std::env::consts::ARCH
            )
        })?;
        // A directory of its own, made here: a name in the shared temp
        // directory that another user could have created first (a link to a
        // file of theirs, say) is never written or run.
        let rustup_dir = private_temp_dir(&std::env::temp_dir(), RUSTUP_TEMP_NAME)
            .map_err(|error| format!("falha ao criar diretório temporário: {error}"))?;
        // Root's alone to write; the user runs rustup-init from it.
        set_mode(&rustup_dir, mode::EXECUTABLE)?;
        let rustup_path = rustup_dir.join("rustup-init");
        let rustup_url = format!("{RUSTUP_BASE_URL}/{target}/rustup-init");
        let result = self.download_and_run_rustup(&rustup_path, &rustup_url);
        fs::remove_dir_all(&rustup_dir).ok();
        result
    }

    /// Downloads rustup-init to `rustup_path`, in [`Self::install_rust`]'s
    /// private directory, and runs it as the user.
    fn download_and_run_rustup(&self, rustup_path: &Path, rustup_url: &str) -> AppResult {
        run(
            command::CURL,
            [
                "--proto",
                "=https",
                "--tlsv1.2",
                "--fail",
                "--location",
                "--output",
                rustup_path.to_string_lossy().as_ref(),
                rustup_url,
            ],
        )?;
        set_mode(rustup_path, mode::EXECUTABLE)?;
        self.run_as_user(rustup_path.as_os_str(), ["-y", "--no-modify-path"], None)
    }

    fn build_application(&self) -> AppResult {
        let gui = self.gui_dir()?;
        if gui_binary_path(gui).is_file() {
            return Ok(());
        }
        let cargo = self.cargo_binary();
        self.run_as_user(cargo.as_os_str(), ["build", "--release"], Some(gui))
    }

    fn install_application_files(&self) -> AppResult {
        let gui = self.gui_dir()?;
        let application = gui_binary_path(gui);
        if !application.is_file() {
            return Err(format!("binário não encontrado: {}", application.display()));
        }
        fs::create_dir_all(Path::new(path::INSTALL_DIR).join(RESOURCES_DIR))
            .map_err(|error| format!("falha ao criar diretório de instalação: {error}"))?;
        copy_file(&application, Path::new(path::APPLICATION))?;
        set_mode(Path::new(path::APPLICATION), mode::EXECUTABLE)?;

        let resources = gui.join(RESOURCES_DIR);
        if resources.is_dir() {
            copy_dir(
                &resources,
                &Path::new(path::INSTALL_DIR).join(RESOURCES_DIR),
            )?;
        }
        let kernel_source = gui.join(KERNEL_DIR);
        let kernel_destination = Path::new(path::INSTALL_DIR).join(KERNEL_DIR);
        copy_kernel_sources(&kernel_source, &kernel_destination)?;
        Ok(())
    }

    fn install_icon(&self) -> AppResult {
        let gui = self.gui_dir()?;
        let preferred = gui.join(RESOURCES_DIR).join(PREFERRED_ICON);
        let fallback = gui.join(RESOURCES_DIR).join(FALLBACK_ICON);
        let source = if preferred.is_file() {
            preferred
        } else {
            fallback
        };
        if source.is_file() {
            copy_file(&source, Path::new(path::ICON))?;
        }
        Ok(())
    }

    fn install_rust_tools(&self) -> AppResult {
        self.stop_rust_tools_for_upgrade()?;
        let executable = running_executable_source()?;
        let aliases = RUST_TOOL_ALIAS_PATHS.map(Path::new);
        let outcome =
            install_multicall_binary(&executable, Path::new(RUST_TOOL_CANONICAL_PATH), &aliases)?;
        if outcome.copied_aliases != 0 {
            eprintln!(
                "    {YELLOW}aviso: hardlinks indisponíveis; {} ferramenta(s) usam cópias independentes{RESET}",
                outcome.copied_aliases
            );
        }
        Ok(())
    }

    fn stop_rust_tools_for_upgrade(&self) -> AppResult {
        let had_running_tool = RUST_TOOL_PROCESSES_TO_STOP.into_iter().any(process_running);
        let _ = self.run_as_user_quiet(
            command::SYSTEMCTL,
            ["--user", "stop", path::HOTKEY_UNIT],
            None,
        );
        for process in RUST_TOOL_PROCESSES_TO_STOP {
            terminate_process(process);
        }
        for process in [LEGACY_HOTKEY_PROCESS, LEGACY_TRAY_PROCESS] {
            terminate_legacy_process(process);
        }
        let grace = Duration::from_secs(timing::PROCESS_SHUTDOWN_GRACE_SECS);
        if had_running_tool {
            thread::sleep(grace);
        }

        // Then up to PROCESS_STOP_WAIT_SECS in all: on SIGTERM the helper
        // first finishes the command in flight, which can take 3 s.
        let running = wait_until_stopped(
            Duration::from_secs(timing::PROCESS_STOP_WAIT_SECS).saturating_sub(grace),
            Duration::from_millis(timing::PROCESS_STOP_POLL_MS),
            || {
                RUST_TOOL_PROCESSES_TO_STOP
                    .into_iter()
                    .filter(|process| process_running(process))
                    .collect::<Vec<_>>()
            },
            thread::sleep,
        );
        if running.is_empty() {
            Ok(())
        } else {
            Err(format!(
                "não foi possível parar os serviços antes da atualização: {}",
                running.join(", ")
            ))
        }
    }

    fn gui_dir(&self) -> AppResult<&Path> {
        self.gui_dir
            .as_deref()
            .ok_or_else(|| "diretório predator-sense-gui não encontrado".into())
    }

    fn kernel_source_root(&self) -> AppResult<PathBuf> {
        find_kernel_source_root(self.gui_dir.as_deref(), Path::new(path::INSTALL_DIR))
            .ok_or_else(|| "código fonte do módulo não encontrado".into())
    }

    fn prebuilt_application(&self) -> Option<PathBuf> {
        self.gui_dir
            .as_ref()
            .map(|gui| gui_binary_path(gui))
            .filter(|binary| binary.is_file())
    }

    fn cargo_binary(&self) -> PathBuf {
        let user_cargo = self.user.home.join(".cargo/bin/cargo");
        if user_cargo.is_file() {
            user_cargo
        } else {
            PathBuf::from(command::CARGO)
        }
    }

    fn has_rust(&self) -> bool {
        self.run_as_user_quiet(self.cargo_binary().as_os_str(), ["--version"], None)
            .is_ok()
    }
}

fn running_executable_source() -> AppResult<PathBuf> {
    let proc_self_exe = Path::new(path::PROC_SELF_EXE);
    if proc_self_exe.is_file() {
        // /proc/self/exe keeps the running inode reachable even when an interactive reinstall
        // has already removed the launch path under /opt/predator-sense.
        Ok(proc_self_exe.to_path_buf())
    } else {
        std::env::current_exe()
            .map_err(|error| format!("não foi possível localizar o instalador: {error}"))
    }
}

fn rustup_target() -> Option<&'static str> {
    match std::env::consts::ARCH {
        "x86_64" => Some("x86_64-unknown-linux-gnu"),
        "aarch64" => Some("aarch64-unknown-linux-gnu"),
        "arm" => Some("armv7-unknown-linux-gnueabihf"),
        _ => None,
    }
}

fn kernel_release() -> AppResult<String> {
    output(command::UNAME, ["-r"])
}

fn has_kernel_headers() -> bool {
    kernel_release()
        .map(|release| {
            Path::new(path::KERNEL_MODULES_DIR)
                .join(release)
                .join(KERNEL_BUILD_DIR)
                .is_dir()
        })
        .unwrap_or(false)
}

/// A new directory under `parent`, named `prefix-<pid>-<n>`, created by this
/// call (mode 0700, as mkdtemp makes one): an existing entry of that name,
/// a link included, is never used, the next name is tried instead.
fn private_temp_dir(parent: &Path, prefix: &str) -> io::Result<PathBuf> {
    let seed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.subsec_nanos())
        .unwrap_or(0);
    let mut last = None;
    for attempt in 0..64u32 {
        let path = parent.join(format!(
            "{prefix}-{}-{}",
            std::process::id(),
            seed.wrapping_add(attempt)
        ));
        match fs::DirBuilder::new().mode(0o700).create(&path) {
            Ok(()) => return Ok(path),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => last = Some(error),
            Err(error) => return Err(error),
        }
    }
    Err(last.unwrap_or_else(|| io::Error::other("no free name")))
}

fn set_mode(path: &Path, bits: u32) -> AppResult {
    fs::set_permissions(path, fs::Permissions::from_mode(bits))
        .map_err(|error| format!("falha ao definir permissões em {}: {error}", path.display()))
}

fn install_multicall_binary(
    source: &Path,
    canonical: &Path,
    aliases: &[&Path],
) -> AppResult<MulticallInstallOutcome> {
    // Hardlinks keep argv[0] and polkit's exact helper path stable while all multicall entrypoints
    // share one inode. Every name is staged and renamed so an interrupted copy cannot truncate the
    // currently installed executable.
    install_multicall_binary_with_linker(source, canonical, aliases, |source, destination| {
        fs::hard_link(source, destination)
    })
}

fn install_multicall_binary_with_linker(
    source: &Path,
    canonical: &Path,
    aliases: &[&Path],
    mut hard_link: impl FnMut(&Path, &Path) -> io::Result<()>,
) -> AppResult<MulticallInstallOutcome> {
    replace_file_atomically(source, canonical)?;

    let mut outcome = MulticallInstallOutcome::default();
    for alias in aliases {
        if replace_alias_atomically(canonical, alias, &mut hard_link)? {
            outcome.hard_linked_aliases += 1;
        } else {
            outcome.copied_aliases += 1;
        }
    }
    Ok(outcome)
}

fn replace_file_atomically(source: &Path, destination: &Path) -> AppResult {
    let staging = staging_path(destination)?;
    fs::remove_file(&staging).ok();
    let result = (|| {
        copy_file(source, &staging)?;
        set_mode(&staging, mode::EXECUTABLE)?;
        rename_file(&staging, destination)
    })();
    if result.is_err() {
        fs::remove_file(staging).ok();
    }
    result
}

fn replace_alias_atomically(
    canonical: &Path,
    alias: &Path,
    hard_link: &mut impl FnMut(&Path, &Path) -> io::Result<()>,
) -> AppResult<bool> {
    let staging = staging_path(alias)?;
    fs::remove_file(&staging).ok();
    let result = (|| {
        let hard_linked = match hard_link(canonical, &staging) {
            Ok(()) => true,
            Err(_) => {
                copy_file(canonical, &staging)?;
                set_mode(&staging, mode::EXECUTABLE)?;
                false
            }
        };
        rename_file(&staging, alias)?;
        Ok(hard_linked)
    })();
    if result.is_err() {
        fs::remove_file(staging).ok();
    }
    result
}

fn staging_path(destination: &Path) -> AppResult<PathBuf> {
    let parent = destination
        .parent()
        .ok_or_else(|| format!("caminho de instalação inválido: {}", destination.display()))?;
    let name = destination
        .file_name()
        .and_then(OsStr::to_str)
        .ok_or_else(|| format!("nome de arquivo inválido: {}", destination.display()))?;
    Ok(parent.join(format!(".{name}.{}.tmp", std::process::id())))
}

fn rename_file(source: &Path, destination: &Path) -> AppResult {
    fs::rename(source, destination).map_err(|error| {
        format!(
            "falha ao ativar {} como {}: {error}",
            source.display(),
            destination.display()
        )
    })
}

fn is_kernel_build_artifact(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(OsStr::to_str) else {
        return true;
    };
    const EXACT_ARTIFACTS: [&str; 3] = ["modules.order", "Module.symvers", ".tmp_versions"];
    const ARTIFACT_SUFFIXES: [&str; 6] = [".o", ".ko", ".mod", ".mod.c", ".mod.o", ".cmd"];
    name.starts_with('.')
        || EXACT_ARTIFACTS.contains(&name)
        || ARTIFACT_SUFFIXES
            .iter()
            .any(|suffix| name.ends_with(suffix))
}

fn copy_kernel_sources(source: &Path, destination: &Path) -> AppResult {
    fs::create_dir_all(destination)
        .map_err(|error| format!("falha ao criar {}: {error}", destination.display()))?;
    for entry in fs::read_dir(source)
        .map_err(|error| format!("falha ao ler {}: {error}", source.display()))?
    {
        let entry = entry.map_err(|error| error.to_string())?;
        if is_kernel_build_artifact(&entry.path()) {
            continue;
        }
        let target = destination.join(entry.file_name());
        if entry.path().is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else {
            copy_file(&entry.path(), &target)?;
        }
    }
    Ok(())
}

/// The udev rules for the lighting and hotkey HID nodes, as written to
/// `path::HID_UDEV_RULE`. Removed with that file on uninstall. The Chicony
/// keyboard's lighting interface is not here: see [`seat_rules_for`].
pub(crate) const HID_RULE: &str = concat!(
    "SUBSYSTEM==\"hidraw\", ATTRS{name}==\"ENEK5130:*\", MODE=\"0660\", GROUP=\"input\"\n",
    "SUBSYSTEM==\"hidraw\", KERNELS==\"0018:0CF2:5130.*\", MODE=\"0660\", GROUP=\"input\"\n",
    // 2024+ generation (issue #26): keyboard/cover-logo RGB moved off
    // this I2C-HID chip entirely onto plain USB HID feature reports
    // sent to a Sunrex keyboard controller and a Darfon logo
    // controller (magic_rgb.rs). Neither ever got a udev rule, so
    // /dev/hidrawN stayed root-only and every write failed with
    // "Permission denied" even though the protocol itself was right.
    "SUBSYSTEM==\"hidraw\", ATTRS{idVendor}==\"05af\", MODE=\"0660\", GROUP=\"input\"\n",
    "SUBSYSTEM==\"hidraw\", ATTRS{idVendor}==\"0d62\", MODE=\"0660\", GROUP=\"input\"\n",
    // Acer embedded controller, exposed as an I2C-HID device. The
    // physical mode-switch key reports here and nowhere else - it
    // generates no input-subsystem event at all - so without read
    // access the hotkey daemon cannot see the key and it stays dead,
    // which is how it shipped.
    //
    // Matched on the Acer vendor id rather than one product id, so the
    // key works on models whose EC reports a different product; the
    // daemon still only opens the device it recognises (hotkey.rs).
    // Read-only for the group on purpose - unlike the RGB controllers
    // above nothing here ever writes to the EC, and this is the one
    // device on the list that can change machine state.
    "SUBSYSTEM==\"hidraw\", KERNELS==\"*:1025:*\", MODE=\"0640\", GROUP=\"input\"\n",
    // The PredatorSense key on the Chicony keyboard (04F2:0117)
    // reports HID usage 0xC9 on the keyboard interface and a vendor
    // consumer usage on interface 2. The kernel maps neither, so the
    // key generates no input event at all and does nothing - the
    // daemon has to read its raw report instead.
    //
    // Interface 2 only: it carries consumer controls, not the
    // keystroke stream, so this grants sight of the key without
    // granting sight of what is typed. Matched on
    // ID_USB_INTERFACE_NUM because the interface number and the
    // vendor/product ids live on different parent devices, and every
    // ATTRS match in one rule has to resolve on the same parent.
    "SUBSYSTEM==\"hidraw\", ENV{ID_VENDOR_ID}==\"04f2\", ENV{ID_MODEL_ID}==\"0117\", ENV{ID_USB_INTERFACE_NUM}==\"02\", MODE=\"0640\", GROUP=\"input\"\n",
);

/// The Chicony keyboard's vendor lighting interface (3): the GUI streams colour and
/// per-key frames to it unprivileged, so it needs read and write here, unlike the
/// read-only interface 2 in [`HID_RULE`]. Through uaccess, for the user of the active
/// local session only, not through the `input` group: nothing else unprivileged opens
/// this interface (the hotkey daemon reads interface 2), and a group grant would hand
/// every feature report of the controller to any process of any member, services
/// included. The node stays 0660 root:root. Only on the models whose keyboard the app
/// writes this way (`dmi::CHICONY_24BIT_MODELS`): the Helios 300 generation's keyboard
/// has the same USB id, and nothing opens its interface 3.
pub(crate) const CHICONY_LIGHTING_RULE: &str = "SUBSYSTEM==\"hidraw\", ENV{ID_VENDOR_ID}==\"04f2\", ENV{ID_MODEL_ID}==\"0117\", ENV{ID_USB_INTERFACE_NUM}==\"03\", TAG+=\"uaccess\"\n";

/// facer's per-zone light bar node, `/dev/acer-lightbar-0`: facer creates it
/// 0660 root:root, and this gives the user of the active local session access
/// (an ACL logind moves with the session), so no other user and no system
/// service can write it or make it call the firmware. Written everywhere:
/// facer creates the node only on the chassis it is confirmed for.
pub(crate) const LIGHT_BAR_SEAT_RULE: &str =
    "SUBSYSTEM==\"acer-lightbar\", KERNEL==\"acer-lightbar-0\", TAG+=\"uaccess\"\n";

/// The rules written to `path::SEAT_UDEV_RULE` on a machine whose DMI
/// `product_name` is `product` ([`CHICONY_LIGHTING_RULE`] on the models that
/// use it). Removed with that file on uninstall.
fn seat_rules_for(product: &str) -> String {
    let mut rules = LIGHT_BAR_SEAT_RULE.to_string();
    if dmi::matches_model(product, dmi::CHICONY_24BIT_MODELS) {
        rules.push_str(CHICONY_LIGHTING_RULE);
    }
    rules
}

impl Installer {
    fn install_permissions(&self) -> AppResult {
        let policy = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE policyconfig PUBLIC "-//freedesktop//DTD PolicyKit Policy Configuration 1.0//EN" "http://www.freedesktop.org/standards/PolicyKit/1/policyconfig.dtd">
<policyconfig>
  <action id="com.predator.sense.helper">
    <description>Predator Sense Hardware Control</description>
    <message>Predator Sense needs permission to control hardware.</message>
    <defaults><allow_any>auth_admin_keep</allow_any><allow_inactive>auth_admin_keep</allow_inactive><allow_active>auth_admin_keep</allow_active></defaults>
    <annotate key="org.freedesktop.policykit.exec.path">{}</annotate>
    <annotate key="org.freedesktop.policykit.exec.allow_gui">true</annotate>
  </action>
</policyconfig>
"#,
            path::HELPER
        );
        write_text(Path::new(path::POLKIT_POLICY), &policy, mode::REGULAR_FILE)?;

        const POLKIT_RULE: &str = r#"polkit.addRule(function(action, subject) {
    if (action.id == "com.predator.sense.helper" && subject.active && subject.local) {
        return polkit.Result.YES;
    }
});
"#;
        write_text(
            Path::new(path::POLKIT_RULE),
            POLKIT_RULE,
            mode::REGULAR_FILE,
        )?;
        run(command::USERMOD, ["-aG", "input", self.user.name.as_str()])?;

        const EC_RULE: &str =
            "SUBSYSTEM==\"chardev\", KERNEL==\"ec\", MODE=\"0640\", GROUP=\"input\"\n";
        write_text(Path::new(path::HID_UDEV_RULE), HID_RULE, mode::REGULAR_FILE)?;
        write_text(Path::new(path::EC_UDEV_RULE), EC_RULE, mode::REGULAR_FILE)?;
        write_text(
            Path::new(path::SEAT_UDEV_RULE),
            &seat_rules_for(dmi::product_name()),
            mode::REGULAR_FILE,
        )?;
        run(command::UDEVADM, ["control", "--reload-rules"])?;
        run(command::UDEVADM, ["trigger"])
    }

    /// Fn+F9/F10 keyboard-illumination keys on the PH315-54 are mapped to
    /// screen brightness instead at the kernel/evdev level (issue #64,
    /// arror403): `systemd`'s upstream `hwdb.d/60-keyboard.hwdb` has an entry
    /// for the sibling `PH315-52` but none for `PH315-54`, confirmed with
    /// `evtest` before/after against the rule below. Not a predator-sense
    /// bug (the app never reads these key codes), but shipping the fix here
    /// gets it to users immediately rather than waiting on it to land
    /// upstream and flow through distro packages.
    ///
    /// A no-op on every other model - see [`keyboard_hwdb_fix_for`].
    fn install_keyboard_hwdb_fix(&self) -> AppResult {
        let Some(rule) = keyboard_hwdb_fix_for(&product_model()) else {
            return Ok(());
        };
        write_text(Path::new(path::KEYBOARD_HWDB_FIX), rule, mode::REGULAR_FILE)?;
        run_optional(command::SYSTEMD_HWDB, ["update"]);
        run_optional(command::UDEVADM, ["trigger"]);
        Ok(())
    }

    fn install_desktop_entry(&self) -> AppResult {
        let desktop = format!(
            "[Desktop Entry]\n\
             Name={}\n\
             Comment=Hardware control for Acer gaming laptops\n\
             Exec={}\n\
             Icon={}\n\
             Terminal=false\n\
             Type=Application\n\
             Categories=System;Utility;HardwareSettings;\n\
             Keywords=predator;acer;rgb;keyboard;fan;temperature;\n\
             StartupWMClass={}\n",
            app::DISPLAY_NAME,
            path::APPLICATION,
            app::ICON_NAME,
            app::DBUS_ID,
        );
        write_text(Path::new(path::DESKTOP_ENTRY), &desktop, mode::REGULAR_FILE)?;
        // An upgrade from the binary-named entry would otherwise list the app
        // twice in the launcher.
        fs::remove_file(path::LEGACY_DESKTOP_ENTRY).ok();
        run_optional(command::GTK_UPDATE_ICON_CACHE, [path::ICON_THEME]);
        run_optional(command::UPDATE_DESKTOP_DATABASE, [path::APPLICATIONS_DIR]);
        Ok(())
    }

    fn install_hotkey_service(&self) -> AppResult {
        let unit_dir = self.user.home.join(USER_SYSTEMD_DIR);
        fs::create_dir_all(&unit_dir)
            .map_err(|error| format!("falha ao criar {}: {error}", unit_dir.display()))?;
        let hotkey_unit = format!(
            "[Unit]\n\
             Description={}\n\
             After=graphical-session.target\n\
             StartLimitIntervalSec={}\n\
             StartLimitBurst={}\n\n\
             [Service]\n\
             ExecStart={}\n\
             Restart=on-failure\n\
             RestartSec={}\n\n\
             [Install]\n\
             WantedBy=default.target\n",
            service::HOTKEY_DESCRIPTION,
            timing::SERVICE_START_LIMIT_INTERVAL_SECS,
            timing::SERVICE_START_LIMIT_BURST,
            path::HOTKEY,
            timing::SERVICE_RESTART_SECS,
        );
        write_text(
            &unit_dir.join(path::HOTKEY_UNIT),
            &hotkey_unit,
            mode::REGULAR_FILE,
        )?;
        run(
            command::CHOWN,
            [
                "-R",
                &format!("{}:{}", self.user.name, self.user.name),
                self.user
                    .home
                    .join(".config/systemd")
                    .to_string_lossy()
                    .as_ref(),
            ],
        )?;
        fs::remove_file(
            self.user
                .home
                .join(USER_AUTOSTART_DIR)
                .join(LEGACY_HOTKEY_ENTRY),
        )
        .ok();
        terminate_process(path::HOTKEY);
        terminate_legacy_process(LEGACY_HOTKEY_PROCESS);

        if let Err(error) = self.run_as_user(command::SYSTEMCTL, ["--user", "daemon-reload"], None)
        {
            eprintln!("    {YELLOW}aviso: systemd --user indisponível: {error}{RESET}");
        } else if let Err(error) = self.run_as_user(
            command::SYSTEMCTL,
            ["--user", "enable", "--now", path::HOTKEY_UNIT],
            None,
        ) {
            eprintln!(
                "    {YELLOW}aviso: o serviço de hotkey iniciará no próximo login: {error}{RESET}"
            );
        }

        // Two ExecStart lines rather than two units: both restore a setting the
        // hardware forgets across a power cycle, and neither may keep the other
        // from running.
        //
        // With Type=oneshot systemd runs them in order and stops at the first
        // unprefixed command that fails, so the order here is load-bearing. The
        // thermal restore goes first with a leading `-`, which makes it
        // non-fatal: a machine without facer.ko, or one whose BIOS update
        // dropped the recorded profile, must not fail the boot service. The
        // temperature ceiling follows, also non-fatal and for the same shape of
        // reason: a CPU with no TCC offset, or a firmware that locks it, must
        // not fail the boot. The battery restore stays last and unprefixed, so
        // it still surfaces its own failure in `systemctl status` exactly as it
        // did before these other commands existed. Putting them the other way
        // round would let a battery write error silently skip the restores.
        let boot_unit = format!(
            "[Unit]\n\
             Description={}\n\
             After=multi-user.target\n\n\
             [Service]\n\
             Type=oneshot\n\
             ExecStart=-{} {} {}\n\
             ExecStart=-{} {} {}\n\
             ExecStart={} {} {}\n\n\
             [Install]\n\
             WantedBy=multi-user.target\n",
            service::BOOT_DESCRIPTION,
            path::HELPER,
            HelperAction::BootReapplyThermal.as_str(),
            self.user.home.display(),
            path::HELPER,
            HelperAction::BootReapplyTempLimit.as_str(),
            self.user.home.display(),
            path::HELPER,
            HelperAction::BootReapplyBattery.as_str(),
            self.user.home.display(),
        );
        write_text(Path::new(path::BOOT_UNIT), &boot_unit, mode::REGULAR_FILE)?;
        run(command::SYSTEMCTL, ["daemon-reload"])?;
        run(command::SYSTEMCTL, BOOT_UNIT_ENABLE_ARGUMENTS)
    }
}

fn modules_load_config() -> String {
    let mut config = String::new();
    for module in KERNEL_MODULE_LOAD_PLAN {
        if !module.persist_at_boot {
            continue;
        }
        config.push_str(module.name);
        config.push('\n');
    }
    config
}

/// Whether `/proc/cpuinfo` names an Intel CPU. Unknown reads as Intel, so a
/// machine whose vendor cannot be read keeps the old behaviour.
fn cpu_is_intel() -> bool {
    fs::read_to_string("/proc/cpuinfo")
        .map(|info| cpuinfo_is_intel(&info))
        .unwrap_or(true)
}

fn cpuinfo_is_intel(info: &str) -> bool {
    match info
        .lines()
        .find_map(|line| line.strip_prefix("vendor_id"))
        .and_then(|rest| rest.split_once(':'))
    {
        Some((_, vendor)) => vendor.trim() == "GenuineIntel",
        None => true,
    }
}

fn apply_module_load_policy(module: KernelModuleLoad, result: AppResult) -> AppResult {
    match module.policy {
        ModuleLoadPolicy::Required => result,
        ModuleLoadPolicy::Optional => {
            if let Err(error) = result {
                eprintln!(
                    "    {YELLOW}aviso: módulo opcional {} não foi carregado: {error}{RESET}",
                    module.name
                );
            }
            Ok(())
        }
    }
}

fn write_text(destination: &Path, contents: &str, permissions: u32) -> AppResult {
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("falha ao criar {}: {error}", parent.display()))?;
    }
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(permissions)
        .open(destination)
        .map_err(|error| format!("falha ao abrir {}: {error}", destination.display()))?;
    file.write_all(contents.as_bytes())
        .map_err(|error| format!("falha ao gravar {}: {error}", destination.display()))?;
    set_mode(destination, permissions)
}

fn run_optional<I, S>(name: &str, args: I)
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    if command_exists(name) {
        let _ = run_quiet(name, args);
    }
}

impl Installer {
    fn install_kernel_module(&self) -> AppResult {
        let source = self.kernel_source_root()?.join(KERNEL_DIR);
        if !source.join(format!("{MODULE_NAME}.c")).is_file() {
            return Err("código fonte do módulo não encontrado".into());
        }
        if !command_exists(command::DKMS) {
            return Err("dkms não está instalado".into());
        }

        for version in self.dkms_registered_versions() {
            let _ = run(
                command::DKMS,
                ["remove", "-m", MODULE_NAME, "-v", &version, "--all"],
            );
            fs::remove_dir_all(dkms_source_dir(&version)).ok();
        }

        // linuwu_sense already claims the same WMI GUIDs facer does. Building and
        // dkms-installing facer here would register its modalias entries too, so both
        // modules become autoload candidates for the same WMI device: on the next boot
        // the kernel tries to bind whichever wins the race, and the loser's class/kobject
        // registration collides with -EEXIST (seen as a boot-time kernel panic on some
        // hardware). The `dkms remove` loop above already stripped any facer version this
        // installer had registered previously, so returning here also heals a system that
        // got into that broken state on an earlier run. RGB still works over HID (see
        // hardware/hid_rgb.rs), and the app reads the generic sysfs interfaces linuwu_sense
        // exposes for everything else (see hardware/setup.rs::AlternativeDriver).
        if self.linuwu_sense_present() {
            fs::remove_file(path::MODULES_LOAD).ok();
            println!(
                "    {YELLOW}⚠ {}{RESET}",
                self.text(Message::LinuwuSenseSkip)
            );
            return Ok(());
        }

        let dkms_source = dkms_source_dir(DKMS_VERSION);
        fs::remove_dir_all(&dkms_source).ok();
        copy_kernel_sources(&source, &dkms_source)?;

        let release = kernel_release()?;
        let kernel_config = Path::new(path::KERNEL_MODULES_DIR)
            .join(&release)
            .join(KERNEL_BUILD_DIR)
            .join(KERNEL_CONFIG_FILE);
        let config = fs::read_to_string(kernel_config).unwrap_or_default();
        let mut build_environment = Vec::new();
        if config.lines().any(|line| line == "CONFIG_CC_IS_CLANG=y") {
            self.ensure_build_tool(command::CLANG)?;
            build_environment.push(("CC", command::CLANG));
            build_environment.push(("HOSTCC", command::CLANG));
        }
        if config.lines().any(|line| line == "CONFIG_LD_IS_LLD=y") {
            self.ensure_build_tool(command::LLD)?;
            build_environment.push(("LD", command::LLD));
        }

        fs::remove_file(
            Path::new(path::KERNEL_MODULES_DIR)
                .join(&release)
                .join(KERNEL_EXTRA_DIR)
                .join(format!("{MODULE_NAME}.ko")),
        )
        .ok();
        run(command::DEPMOD, ["-a"])?;
        run(
            command::DKMS,
            ["add", "-m", MODULE_NAME, "-v", DKMS_VERSION],
        )?;
        run_with_env(
            command::DKMS,
            ["build", "-m", MODULE_NAME, "-v", DKMS_VERSION],
            &build_environment,
        )?;
        run_with_env(
            command::DKMS,
            ["install", "-m", MODULE_NAME, "-v", DKMS_VERSION, "--force"],
            &build_environment,
        )?;

        const MODPROBE_CONFIG: &str = "blacklist acer_wmi\n";
        let modules_at_boot = modules_load_config();
        write_text(
            Path::new(path::MODULES_LOAD),
            &modules_at_boot,
            mode::REGULAR_FILE,
        )?;
        write_text(
            Path::new(path::MODPROBE_CONFIG),
            MODPROBE_CONFIG,
            mode::REGULAR_FILE,
        )?;

        for module in [ACER_WMI_MODULE_NAME, MODULE_NAME] {
            let _ = run_quiet(command::RMMOD, [module]);
        }
        for module in KERNEL_MODULE_LOAD_PLAN {
            if module.skip_on_this_cpu(cpu_is_intel()) {
                continue;
            }
            apply_module_load_policy(module, run(command::MODPROBE, [module.name]))?;
        }
        self.restart_hotkey_service();
        Ok(())
    }

    /// The hotkey stage runs before the module one, so on a first install, or
    /// after the module was rebuilt, the daemon started while facer was gone
    /// and never found the Acer WMI input node. Restarting it once the module
    /// is back makes it look again. `try-restart` leaves a stopped service
    /// alone, and a failure here is only a warning.
    fn restart_hotkey_service(&self) {
        if let Err(error) = self.run_as_user(
            command::SYSTEMCTL,
            ["--user", "try-restart", path::HOTKEY_UNIT],
            None,
        ) {
            eprintln!(
                "    {YELLOW}aviso: não foi possível reiniciar o serviço de hotkey: {error}{RESET}"
            );
        }
    }

    fn ensure_build_tool(&self, executable: &str) -> AppResult {
        if command_exists(executable) {
            return Ok(());
        }
        let package = if executable == command::LLD {
            "lld"
        } else {
            executable
        };
        match PackageManager::detect()? {
            PackageManager::Dnf => run(command::DNF, ["install", "-y", package]),
            PackageManager::Pacman => {
                run(command::PACMAN, ["-S", "--noconfirm", "--needed", package])
            }
            PackageManager::Apt => run_apt(["install", "-y", package]),
            PackageManager::Zypper => {
                run(command::ZYPPER, ["--non-interactive", "install", package])
            }
        }
    }

    fn dkms_registered_versions(&self) -> Vec<String> {
        output(command::DKMS, ["status", MODULE_NAME])
            .map(|contents| parse_dkms_versions(&contents, MODULE_NAME))
            .unwrap_or_default()
    }

    fn linuwu_sense_present(&self) -> bool {
        is_module_loaded(LINUWU_MODULE_NAME)
            || output(command::DKMS, ["status"])
                .map(|contents| {
                    contents.lines().any(|line| {
                        LINUWU_DKMS_NAMES.iter().any(|name| {
                            line.starts_with(&format!("{name}/"))
                                || line.starts_with(&format!("{name},"))
                        })
                    })
                })
                .unwrap_or(false)
    }

    fn reload_module(&self) -> AppResult {
        self.draw_header();
        println!("  {BOLD}{}{RESET}\n", self.text(Message::ReloadModule));
        self.install_kernel_module()
    }
}

fn dkms_source_dir(version: &str) -> PathBuf {
    Path::new(path::DKMS_SOURCE_DIR).join(format!("{MODULE_NAME}-{version}"))
}

fn parse_dkms_versions(contents: &str, module: &str) -> Vec<String> {
    let prefix = format!("{module}/");
    contents
        .lines()
        .filter_map(|line| {
            line.strip_prefix(&prefix)
                .and_then(|rest| rest.split_once(',').map(|(version, _)| version))
                .filter(|version| !version.is_empty())
                .map(str::to_string)
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn run_with_env<I, S>(name: &str, args: I, environment: &[(&str, &str)]) -> AppResult
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let status = Command::new(name)
        .args(args)
        .envs(environment.iter().copied())
        .status()
        .map_err(|error| format!("não foi possível executar {name}: {error}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{name} terminou com {status}"))
    }
}

fn is_module_loaded(module: &str) -> bool {
    fs::read_to_string(path::PROC_MODULES)
        .map(|contents| {
            contents
                .lines()
                .filter_map(|line| line.split_whitespace().next())
                .any(|name| name == module)
        })
        .unwrap_or(false)
}

impl Installer {
    fn is_installed(&self) -> bool {
        Path::new(path::APPLICATION).is_file()
    }

    fn is_hotkey_active(&self) -> bool {
        self.user
            .home
            .join(USER_SYSTEMD_DIR)
            .join(path::HOTKEY_UNIT)
            .is_file()
            && process_running(path::HOTKEY)
    }

    fn show_status(&self, interactive: bool) {
        if interactive {
            self.draw_header();
            println!("  {BOLD}{CYAN}{}{RESET}", self.text(Message::System));
            println!("  {DIM}{}{RESET}", "─".repeat(FILE_SEPARATOR_WIDTH));
            println!("  Distro: {}", distro_name());
            println!("  Model:  {}", product_model());
            println!(
                "  Kernel: {}",
                kernel_release().unwrap_or_else(|_| "unknown".into())
            );
            println!("  Arch:   linux/{}\n", std::env::consts::ARCH);
            println!("  {BOLD}{CYAN}{}{RESET}", self.text(Message::Components));
            println!("  {DIM}{}{RESET}", "─".repeat(FILE_SEPARATOR_WIDTH));
        }
        self.print_component(self.text(Message::Application), self.is_installed());
        self.print_component(self.text(Message::Module), is_module_loaded(MODULE_NAME));
        self.print_component(self.text(Message::PredatorKey), self.is_hotkey_active());
        self.print_component(
            self.text(Message::MenuShortcut),
            Path::new(path::DESKTOP_ENTRY).is_file(),
        );
        if interactive {
            self.print_component("Rust", self.has_rust());
            self.print_component(
                "GTK4 dev",
                run_quiet(command::PKG_CONFIG, ["--exists", "gtk4"]).is_ok(),
            );
            self.print_component(self.text(Message::KernelHeaders), has_kernel_headers());
            println!("\n  {BOLD}{CYAN}{}{RESET}", self.text(Message::Devices));
            println!("  {DIM}{}{RESET}", "─".repeat(FILE_SEPARATOR_WIDTH));
            self.print_component(
                path::KEYBOARD_DEVICE,
                Path::new(path::KEYBOARD_DEVICE).exists(),
            );
            self.print_component(
                path::STATIC_KEYBOARD_DEVICE,
                Path::new(path::STATIC_KEYBOARD_DEVICE).exists(),
            );
            self.press_enter();
        }
    }

    fn print_component(&self, name: &str, available: bool) {
        let (color, marker) = if available {
            (GREEN, "✓")
        } else {
            (RED, "✗")
        };
        println!("  {color}●{RESET} {name:<25} {color}{marker}{RESET}");
    }

    fn uninstall(&self, interactive: bool) -> AppResult {
        if interactive {
            self.draw_header();
        }
        println!("  {YELLOW}{}{RESET}\n", self.text(Message::Removing));

        // Before the binary goes away: otherwise every Claude Code event would
        // run a hook command that no longer exists. Runs as the session user,
        // so their settings.json keeps its owner, mode and any symlink.
        if Path::new(path::APPLICATION).exists() {
            let _ = self.run_as_user_quiet(
                path::APPLICATION,
                [predator_sense_protocol::internal::CLAUDE_CODE_REMOVE_HOOKS_ARGUMENT],
                None,
            );
        }

        for process in [path::APPLICATION, path::HOTKEY, path::TRAY] {
            terminate_process(process);
        }
        for legacy_process in [LEGACY_HOTKEY_PROCESS, LEGACY_TRAY_PROCESS] {
            terminate_legacy_process(legacy_process);
        }
        thread::sleep(Duration::from_secs(timing::PROCESS_SHUTDOWN_GRACE_SECS));

        let _ = self.run_as_user_quiet(
            command::SYSTEMCTL,
            ["--user", "disable", "--now", path::HOTKEY_UNIT],
            None,
        );
        fs::remove_file(
            self.user
                .home
                .join(USER_SYSTEMD_DIR)
                .join(path::HOTKEY_UNIT),
        )
        .ok();
        fs::remove_file(
            self.user
                .home
                .join(USER_AUTOSTART_DIR)
                .join(LEGACY_HOTKEY_ENTRY),
        )
        .ok();
        let _ = self.run_as_user_quiet(command::SYSTEMCTL, ["--user", "daemon-reload"], None);

        let _ = run_quiet(
            command::SYSTEMCTL,
            ["disable", "--now", path::BOOT_UNIT_NAME],
        );
        fs::remove_file(path::BOOT_UNIT).ok();
        let _ = run_quiet(command::SYSTEMCTL, ["daemon-reload"]);

        if command_exists(command::DKMS) {
            for version in self.dkms_registered_versions() {
                let _ = run_quiet(
                    command::DKMS,
                    ["remove", "-m", MODULE_NAME, "-v", &version, "--all"],
                );
                fs::remove_dir_all(dkms_source_dir(&version)).ok();
            }
        }
        for file in [
            path::MODULES_LOAD,
            path::MODPROBE_CONFIG,
            path::HID_UDEV_RULE,
            path::EC_UDEV_RULE,
            path::SEAT_UDEV_RULE,
            path::KEYBOARD_HWDB_FIX,
            path::DESKTOP_ENTRY,
            path::LEGACY_DESKTOP_ENTRY,
            path::ICON,
            path::POLKIT_POLICY,
            path::POLKIT_RULE,
            path::TRAY_LOCK,
            path::TRAY_LOG,
        ] {
            fs::remove_file(file).ok();
        }
        fs::remove_dir_all(path::INSTALL_DIR).ok();
        let _ = run_quiet(command::UDEVADM, ["control", "--reload-rules"]);
        run_optional(command::SYSTEMD_HWDB, ["update"]);
        run_optional(command::UPDATE_DESKTOP_DATABASE, [path::APPLICATIONS_DIR]);
        run_optional(command::GTK_UPDATE_ICON_CACHE, [path::ICON_THEME]);

        for message in [
            Message::RemovedApplication,
            Message::RemovedMenu,
            Message::RemovedHotkey,
            Message::RemovedService,
        ] {
            println!("  {GREEN}✓ {}{RESET}", self.text(message));
        }
        println!("\n  {DIM}{}{RESET}", self.text(Message::NoteModule));
        if interactive {
            self.press_enter();
        }
        Ok(())
    }

    fn run_as_user<I, S, P>(&self, program: P, args: I, directory: Option<&Path>) -> AppResult
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
        P: AsRef<OsStr>,
    {
        let mut command = self.user_command(program, args);
        if let Some(directory) = directory {
            command.current_dir(directory);
        }
        let status = command
            .status()
            .map_err(|error| format!("falha ao executar como {}: {error}", self.user.name))?;
        if status.success() {
            Ok(())
        } else {
            Err(format!(
                "comando executado como {} terminou com {status}",
                self.user.name
            ))
        }
    }

    fn run_as_user_quiet<I, S, P>(&self, program: P, args: I, directory: Option<&Path>) -> AppResult
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
        P: AsRef<OsStr>,
    {
        let mut command = self.user_command(program, args);
        command.stdout(Stdio::null()).stderr(Stdio::null());
        if let Some(directory) = directory {
            command.current_dir(directory);
        }
        let status = command
            .status()
            .map_err(|error| format!("falha ao executar como {}: {error}", self.user.name))?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("comando terminou com {status}"))
        }
    }

    fn user_command<I, S, P>(&self, program: P, args: I) -> Command
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
        P: AsRef<OsStr>,
    {
        let runtime = self.user.runtime_dir();
        let bus = runtime.join("bus");
        // SAFETY: geteuid has no preconditions.
        let already_user = unsafe { libc::geteuid() } == self.user.uid;
        let mut command = if already_user {
            Command::new(program.as_ref())
        } else {
            let mut command = Command::new(command::SUDO);
            command
                .arg("-u")
                .arg(&self.user.name)
                .arg("--")
                .arg(command::ENV)
                .arg(format!("HOME={}", self.user.home.display()))
                .arg(format!("USER={}", self.user.name))
                .arg(format!("XDG_RUNTIME_DIR={}", runtime.display()))
                .arg(format!(
                    "DBUS_SESSION_BUS_ADDRESS=unix:path={}",
                    bus.display()
                ))
                .arg(program.as_ref());
            command
        };
        command
            .env("HOME", &self.user.home)
            .env("USER", &self.user.name)
            .env("XDG_RUNTIME_DIR", &runtime)
            .env(
                "DBUS_SESSION_BUS_ADDRESS",
                format!("unix:path={}", bus.display()),
            )
            .args(args);
        if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
            command.env("DISPLAY", app::DEFAULT_DISPLAY);
        }
        command
    }
}

fn distro_name() -> String {
    fs::read_to_string(path::OS_RELEASE)
        .ok()
        .and_then(|contents| {
            contents
                .lines()
                .find_map(|line| line.strip_prefix("PRETTY_NAME="))
                .map(|value| value.trim_matches('"').to_string())
        })
        .unwrap_or_else(|| "Linux".into())
}

fn product_model() -> String {
    fs::read_to_string(path::PRODUCT_NAME)
        .map(|value| value.trim().to_string())
        .unwrap_or_else(|_| "unknown".into())
}

/// The udev hwdb rule content for [`Installer::install_keyboard_hwdb_fix`],
/// gated to the one model this was confirmed against (issue #64) - `None`
/// on anything else, since a rule for the wrong keyboard controller would
/// be a guess, not a verified fix. Pure and file-system-free so the gating
/// is testable without touching `/etc`.
fn keyboard_hwdb_fix_for(product: &str) -> Option<&'static str> {
    if !product.contains("PH315-54") {
        return None;
    }
    // hwdb syntax requires each property line indented by exactly one
    // space - a backslash-newline source continuation would strip that
    // along with the line's own leading whitespace, so the "\n " here is
    // deliberate, not decorative indentation.
    Some(concat!(
        "evdev:atkbd:dmi:bvn*:bvr*:bd*:svnAcer*:pnPredator*PH*315-54:*\n",
        " KEYBOARD_KEY_ef=kbdillumup\n",
        " KEYBOARD_KEY_f0=kbdillumdown\n",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::os::unix::fs::MetadataExt;
    use tempfile::tempdir;

    #[test]
    fn the_release_directory_is_private_and_removed_at_the_end() {
        let parent = tempdir().unwrap();
        let base = private_temp_dir(parent.path(), "predator-sense-release-v0").unwrap();
        let meta = fs::symlink_metadata(&base).unwrap();
        assert!(meta.is_dir());
        assert_eq!(meta.mode() & 0o777, 0o700);
        let gui = base.join("source").join("predator-sense-gui");
        fs::create_dir_all(&gui).unwrap();
        fs::write(gui.join("file"), b"x").unwrap();
        let mut installer = Installer {
            language: Language::detect(),
            user: UserContext {
                name: "nobody".into(),
                home: parent.path().to_path_buf(),
                uid: 65534,
            },
            gui_dir: Some(gui),
            release_dir: Some(base.clone()),
        };
        installer.remove_release_dir();
        assert!(!base.exists(), "removed");
        assert_eq!(
            installer.gui_dir, None,
            "no GUI directory left pointing into it"
        );
        assert_eq!(installer.release_dir, None);
        // A GUI directory elsewhere (a source checkout) is kept.
        installer.gui_dir = Some(parent.path().to_path_buf());
        installer.remove_release_dir();
        assert_eq!(installer.gui_dir.as_deref(), Some(parent.path()));
    }

    #[test]
    fn a_private_temp_dir_is_new_and_owner_only() {
        let parent = tempdir().unwrap();
        let first = private_temp_dir(parent.path(), "rustup").unwrap();
        let second = private_temp_dir(parent.path(), "rustup").unwrap();
        assert_ne!(first, second);
        for dir in [&first, &second] {
            let meta = fs::symlink_metadata(dir).unwrap();
            assert!(meta.is_dir());
            assert_eq!(meta.mode() & 0o777, 0o700);
            assert!(dir.starts_with(parent.path()));
        }
    }

    /// `wait_until_stopped` against processes that exit after `exits_after`
    /// of waiting (`None`: never), on a clock made of the sleeps it asks for.
    fn simulate_stop(
        limit: Duration,
        exits_after: Option<Duration>,
    ) -> (Vec<&'static str>, Duration) {
        let waited = Cell::new(Duration::ZERO);
        let left = wait_until_stopped(
            limit,
            Duration::from_millis(timing::PROCESS_STOP_POLL_MS),
            || match exits_after {
                Some(after) if waited.get() >= after => Vec::new(),
                _ => vec![path::HELPER],
            },
            |step| waited.set(waited.get() + step),
        );
        (left, waited.get())
    }

    #[test]
    fn nothing_running_is_not_waited_for() {
        let (left, waited) = simulate_stop(Duration::from_secs(4), Some(Duration::ZERO));
        assert!(left.is_empty());
        assert_eq!(waited, Duration::ZERO);
    }

    #[test]
    fn the_wait_ends_as_soon_as_everything_has_exited() {
        let exits_after = Some(Duration::from_millis(250));
        let (left, waited) = simulate_stop(Duration::from_secs(4), exits_after);
        assert!(left.is_empty());
        assert!(waited < Duration::from_millis(400), "{waited:?}");
    }

    #[test]
    fn what_never_exits_is_reported_after_exactly_the_limit() {
        let limit = Duration::from_millis(4_050);
        let (left, waited) = simulate_stop(limit, None);
        assert_eq!(left, [path::HELPER]);
        assert_eq!(waited, limit);
    }

    #[test]
    fn an_upgrade_outwaits_a_helper_finishing_the_command_in_flight() {
        // On SIGTERM the helper waits up to IN_FLIGHT_WAIT for a command in
        // flight, then hands back a keyboard timer it switched off and exits.
        // The upgrade used to give up after its 1 s grace.
        let grace = Duration::from_secs(timing::PROCESS_SHUTDOWN_GRACE_SECS);
        let total = Duration::from_secs(timing::PROCESS_STOP_WAIT_SECS);
        let helper_exit = crate::helper::IN_FLIGHT_WAIT + Duration::from_millis(500);
        let margin = Duration::from_secs(1);
        assert!(total >= helper_exit + margin, "a margin to spare");
        let (left, _) = simulate_stop(total - grace, Some(helper_exit - grace));
        assert!(left.is_empty(), "the helper was still being waited for");
    }

    #[test]
    fn parses_cli_without_silently_falling_back_to_menu() {
        assert_eq!(
            InstallerCommand::parse(&[]).unwrap(),
            InstallerCommand::Interactive
        );
        assert_eq!(
            InstallerCommand::parse(&["--status".into()]).unwrap(),
            InstallerCommand::Status
        );
        assert!(InstallerCommand::parse(&["--unknown".into()]).is_err());
        assert!(InstallerCommand::parse(&["--status".into(), "extra".into()]).is_err());
    }

    #[test]
    fn apt_commands_include_a_bounded_native_lock_wait() {
        assert_eq!(
            apt_arguments(["install", "-y", "example-package"]),
            [
                "-o",
                "DPkg::Lock::Timeout=120",
                "install",
                "-y",
                "example-package",
            ]
            .map(OsString::from)
        );
    }

    #[test]
    fn the_tcc_module_is_skipped_off_intel() {
        let tcc = KernelModuleLoad::on_demand(predator_sense_protocol::temp_limit::KERNEL_MODULE);
        assert!(tcc.skip_on_this_cpu(false));
        assert!(!tcc.skip_on_this_cpu(true));
        let wmi = KernelModuleLoad::required("wmi");
        assert!(!wmi.skip_on_this_cpu(false));
    }

    #[test]
    fn cpuinfo_vendor_is_read_from_the_first_vendor_id_line() {
        assert!(cpuinfo_is_intel("processor\t: 0\nvendor_id\t: GenuineIntel\n"));
        assert!(!cpuinfo_is_intel("processor\t: 0\nvendor_id\t: AuthenticAMD\n"));
        // No vendor line (some non-x86 layouts): keep the old behaviour.
        assert!(cpuinfo_is_intel("processor\t: 0\n"));
    }

    #[test]
    fn a_missing_lock_file_is_not_held() {
        assert!(!lock_file_is_held(Path::new("/nonexistent/predator-lock")));
    }

    #[test]
    fn the_busy_message_names_the_locks_and_says_nothing_was_removed() {
        let message = package_manager_busy_message(&[PathBuf::from("/var/lib/dpkg/lock-frontend")]);
        assert!(message.contains("/var/lib/dpkg/lock-frontend"));
        assert!(message.contains("Nada foi removido"));
    }

    #[test]
    fn the_lock_wait_gives_up_after_the_limit_and_reports_what_is_held() {
        let mut slept = Duration::ZERO;
        let held = wait_until_stopped(
            Duration::from_secs(9),
            Duration::from_secs(3),
            || vec![PathBuf::from("/var/lib/apt/lists/lock")],
            |step| slept += step,
        );
        assert_eq!(held.len(), 1);
        assert_eq!(slept, Duration::from_secs(9));
    }

    #[test]
    fn resolves_the_current_user_through_nss_by_uid_and_name() {
        // SAFETY: geteuid has no preconditions.
        let uid = unsafe { libc::geteuid() };
        let by_uid = lookup_user_by_uid(uid).unwrap().unwrap();
        let by_name = lookup_user_by_name(&by_uid.name).unwrap().unwrap();

        assert_eq!(by_uid, by_name);
        assert_eq!(by_uid.uid, uid);
        assert!(!by_uid.home.as_os_str().is_empty());
    }

    #[test]
    fn reads_the_running_binary_through_proc_self_exe() {
        let source = running_executable_source().unwrap();
        assert_eq!(source, PathBuf::from(path::PROC_SELF_EXE));
        assert!(source.is_file());
    }

    #[test]
    fn parses_and_deduplicates_dkms_versions() {
        let status = "facer/0.2, 6.8.0, x86_64: installed\nfacer/0.1, 6.7.0, x86_64: built\nfacer/0.2, 6.9.0, x86_64: installed\nother/1.0, 6.8.0: installed";
        assert_eq!(parse_dkms_versions(status, MODULE_NAME), ["0.1", "0.2"]);
    }

    #[test]
    fn distinguishes_kernel_sources_from_build_artifacts() {
        assert!(!is_kernel_build_artifact(Path::new("facer.c")));
        assert!(!is_kernel_build_artifact(Path::new("dkms.conf")));
        assert!(is_kernel_build_artifact(Path::new("facer.ko")));
        assert!(is_kernel_build_artifact(Path::new(".facer.o.cmd")));
    }

    #[test]
    fn supports_known_rustup_architecture() {
        if matches!(std::env::consts::ARCH, "x86_64" | "aarch64" | "arm") {
            assert!(rustup_target().is_some());
        }
    }

    #[test]
    fn separates_complete_gui_sources_from_installed_kernel_sources() {
        let temporary = tempdir().unwrap();
        let source = temporary.path().join("source");
        let installed = temporary.path().join("installed");
        let unrelated = temporary.path().join("unrelated");
        let missing = temporary.path().join("missing");

        for directory in [&source, &installed, &unrelated] {
            let kernel = directory.join(KERNEL_DIR);
            fs::create_dir_all(&kernel).unwrap();
            fs::write(kernel.join(format!("{MODULE_NAME}.c")), "").unwrap();
        }
        fs::write(source.join(GUI_MANIFEST), "").unwrap();

        assert_eq!(
            detect_gui_dir_from_candidates([source.clone()]),
            Some(source.clone())
        );
        assert_eq!(detect_gui_dir_from_candidates([installed.clone()]), None);
        assert_eq!(detect_gui_dir_from_candidates([unrelated.clone()]), None);
        assert_eq!(
            find_kernel_source_root(None, &installed),
            Some(installed.clone())
        );
        assert_eq!(
            find_kernel_source_root(Some(&source), &installed),
            Some(source)
        );
        assert_eq!(find_kernel_source_root(None, &missing), None);
    }

    #[test]
    fn applies_kernel_module_load_policy() {
        let optional_modules = KERNEL_MODULE_LOAD_PLAN
            .iter()
            .filter(|module| module.policy == ModuleLoadPolicy::Optional)
            .map(|module| module.name)
            .collect::<Vec<_>>();

        assert_eq!(
            optional_modules,
            [
                ACER_WMI_BATTERY_MODULE_NAME,
                ACPI_EC_MODULE_NAME,
                // Only Intel parts publish the TCC offset, and the machine is
                // fully usable without a temperature ceiling, so a failure to
                // load this one must not fail the install.
                predator_sense_protocol::temp_limit::KERNEL_MODULE,
            ]
        );

        // ...but it must not reach the static modules-load file, which has no
        // optional entries: forcing it on AMD would fail that service at every
        // boot.
        assert!(!modules_load_config()
            .contains(predator_sense_protocol::temp_limit::KERNEL_MODULE));
        assert_eq!(
            KERNEL_MODULE_LOAD_PLAN
                .iter()
                .find(|module| module.name == MODULE_NAME)
                .map(|module| module.policy),
            Some(ModuleLoadPolicy::Required)
        );

        let required = KernelModuleLoad::required(MODULE_NAME);
        let optional = KernelModuleLoad::optional(ACPI_EC_MODULE_NAME);
        assert_eq!(
            apply_module_load_policy(required, Err("required failure".into())).unwrap_err(),
            "required failure"
        );
        assert!(apply_module_load_policy(optional, Err("device unavailable".into())).is_ok());
    }

    #[test]
    fn enables_boot_reapply_without_starting_it_during_install() {
        assert_eq!(BOOT_UNIT_ENABLE_ARGUMENTS, ["enable", path::BOOT_UNIT_NAME]);
        assert!(!BOOT_UNIT_ENABLE_ARGUMENTS.contains(&"--now"));
    }

    #[test]
    fn renders_every_persisted_module_in_boot_order() {
        let expected = KERNEL_MODULE_LOAD_PLAN
            .iter()
            .filter(|module| module.persist_at_boot)
            .map(|module| module.name)
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";

        assert_eq!(modules_load_config(), expected);
        // The distinction has to be real, or the filter above is vacuous.
        assert!(KERNEL_MODULE_LOAD_PLAN
            .iter()
            .any(|module| !module.persist_at_boot));
    }

    #[test]
    fn installs_and_updates_multicall_tools_as_one_inode() {
        let temporary = tempdir().unwrap();
        let source = temporary.path().join("downloaded-installer");
        let canonical = temporary.path().join(binary::INSTALLER);
        let helper = temporary.path().join(binary::HELPER);
        let hotkey = temporary.path().join(binary::HOTKEY);
        let tray = temporary.path().join(binary::TRAY);
        let aliases = [helper.as_path(), hotkey.as_path(), tray.as_path()];
        fs::write(&source, "version one").unwrap();

        let first = install_multicall_binary(&source, &canonical, &aliases).unwrap();
        assert_eq!(first.hard_linked_aliases, aliases.len());
        assert_eq!(first.copied_aliases, 0);
        let first_metadata = fs::metadata(&canonical).unwrap();
        let first_inode = first_metadata.ino();
        assert_eq!(first_metadata.nlink(), (aliases.len() + 1) as u64);
        assert_ne!(first_metadata.mode() & 0o111, 0);
        for alias in aliases {
            let metadata = fs::metadata(alias).unwrap();
            assert_eq!(metadata.ino(), first_inode);
            assert_eq!(metadata.dev(), first_metadata.dev());
        }

        fs::write(&source, "version two").unwrap();
        let second = install_multicall_binary(&source, &canonical, &aliases).unwrap();
        assert_eq!(second.hard_linked_aliases, aliases.len());
        let second_metadata = fs::metadata(&canonical).unwrap();
        assert_ne!(second_metadata.ino(), first_inode);
        assert_eq!(second_metadata.nlink(), (aliases.len() + 1) as u64);
        assert_eq!(fs::read_to_string(&canonical).unwrap(), "version two");
        for alias in aliases {
            let metadata = fs::metadata(alias).unwrap();
            assert_eq!(metadata.ino(), second_metadata.ino());
            assert_eq!(metadata.dev(), second_metadata.dev());
        }
    }

    #[test]
    fn falls_back_to_independent_alias_copies_when_hardlinks_fail() {
        let temporary = tempdir().unwrap();
        let source = temporary.path().join("downloaded-installer");
        let canonical = temporary.path().join(binary::INSTALLER);
        let helper = temporary.path().join(binary::HELPER);
        let hotkey = temporary.path().join(binary::HOTKEY);
        let tray = temporary.path().join(binary::TRAY);
        let aliases = [helper.as_path(), hotkey.as_path(), tray.as_path()];
        fs::write(&source, "multicall binary").unwrap();

        let outcome = install_multicall_binary_with_linker(
            &source,
            &canonical,
            &aliases,
            |_source, _destination| {
                Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "hardlinks disabled",
                ))
            },
        )
        .unwrap();

        assert_eq!(outcome.hard_linked_aliases, 0);
        assert_eq!(outcome.copied_aliases, aliases.len());
        let canonical_inode = fs::metadata(&canonical).unwrap().ino();
        for alias in aliases {
            assert_ne!(fs::metadata(alias).unwrap().ino(), canonical_inode);
            assert_eq!(fs::read_to_string(alias).unwrap(), "multicall binary");
        }
    }

    #[test]
    fn keyboard_hwdb_fix_is_scoped_to_the_one_confirmed_model() {
        assert!(keyboard_hwdb_fix_for("Predator PH315-54").is_some());
        // DMI product_name doesn't always come back trimmed to exactly the
        // marketing name - contains(), not equality, is deliberate.
        assert!(keyboard_hwdb_fix_for("Acer Predator PH315-54_998_2.007").is_some());
        assert!(keyboard_hwdb_fix_for("Predator PH315-52").is_none());
        assert!(keyboard_hwdb_fix_for("Predator PH315-55").is_none());
        assert!(keyboard_hwdb_fix_for("unknown").is_none());
    }

    #[test]
    fn keyboard_hwdb_fix_content_matches_the_confirmed_rule() {
        let rule = keyboard_hwdb_fix_for("Predator PH315-54").unwrap();
        assert!(rule.contains("pnPredator*PH*315-54:*"));
        assert!(rule.contains(" KEYBOARD_KEY_ef=kbdillumup"));
        assert!(rule.contains(" KEYBOARD_KEY_f0=kbdillumdown"));
    }
}

#[cfg(test)]
mod hid_rule_tests {
    use super::{seat_rules_for, HID_RULE};

    const LIGHTING_LINE: &str = "SUBSYSTEM==\"hidraw\", ENV{ID_VENDOR_ID}==\"04f2\", ENV{ID_MODEL_ID}==\"0117\", ENV{ID_USB_INTERFACE_NUM}==\"03\", TAG+=\"uaccess\"";

    fn lighting_lines(rules: &str) -> usize {
        rules.lines().filter(|l| *l == LIGHTING_LINE).count()
    }

    #[test]
    fn chicony_lighting_interface_rule_appears_once_on_the_listed_models_only() {
        assert_eq!(lighting_lines(&seat_rules_for("Predator PH16-71")), 1);
        // The Helios 300 generation: the same USB id, its interface 3 never opened.
        assert_eq!(lighting_lines(&seat_rules_for("Predator PH317-56")), 0);
        assert_eq!(lighting_lines(&seat_rules_for("")), 0, "no DMI name");
        // Nowhere in the HID rules, which every model gets, and never to a group.
        assert!(!HID_RULE.contains("ID_USB_INTERFACE_NUM}==\"03\""));
        assert!(!seat_rules_for("Predator PH16-71").contains("GROUP="));
    }

    #[test]
    fn the_light_bar_node_goes_to_the_active_session_only() {
        assert!(super::path::SEAT_UDEV_RULE.starts_with("/etc/udev/rules.d/70-"));
        for product in ["Predator PH16-71", "Predator PH317-56", ""] {
            let rules = seat_rules_for(product);
            let lines: Vec<_> = rules
                .lines()
                .filter(|l| l.contains("acer-lightbar"))
                .collect();
            assert_eq!(
                lines,
                ["SUBSYSTEM==\"acer-lightbar\", KERNEL==\"acer-lightbar-0\", TAG+=\"uaccess\""]
            );
            assert!(!rules.contains("GROUP=") && !rules.contains("MODE="));
        }
    }

    #[test]
    fn chicony_interface_two_rule_stays_read_only() {
        let lines: Vec<_> = HID_RULE
            .lines()
            .filter(|l| l.contains("ID_USB_INTERFACE_NUM}==\"02\""))
            .collect();
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("MODE=\"0640\""));
    }
}
