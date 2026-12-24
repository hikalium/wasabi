//! Integration test: boot the OS, wait for DHCP, run the apps that
//! use the network, and quit QEMU with the verdict.
//!
//! Run with `cargo test --test net_apps`. Each app runs as a task of
//! its own, and the network is driven by other tasks, so this also
//! shows that an app gives the CPU to those tasks while its system
//! call waits.
#![no_std]
#![no_main]

use core::panic::PanicInfo;
use core::time::Duration;
use wasabi::app::AppTask;
use wasabi::app::LoadedApp;
use wasabi::boot::run_system;
use wasabi::boot::setup_system;
use wasabi::executor::sleep;
use wasabi::executor::spawn_global;
use wasabi::fs::find_root_file;
use wasabi::hpet::global_timestamp;
use wasabi::nic;
use wasabi::println;
use wasabi::qemu::exit_qemu;
use wasabi::qemu::QemuExitCode;
use wasabi::result::Result;
use wasabi::stack::run_on_os_stack;
use wasabi::uefi::EfiHandle;
use wasabi::uefi::EfiSystemTable;
use wasabi::x86::AppExit;

/// How long to wait for DHCP to hand us an IP and a default router.
const DHCP_WAIT: Duration = Duration::from_secs(10);
/// Absolute upper bound on the whole test, in case something stalls before
/// a verdict is produced.
const WATCHDOG: Duration = Duration::from_secs(60);

#[no_mangle]
fn efi_main(image_handle: EfiHandle, efi_system_table: &EfiSystemTable) {
    // This runs on the stack of the firmware, which is small.
    run_on_os_stack(|| os_main(image_handle, efi_system_table))
}

fn os_main(image_handle: EfiHandle, efi_system_table: &EfiSystemTable) -> ! {
    // Hold the GDT/IDT for the life of the OS (see boot::setup_system docs):
    // run_system() never returns, so this named binding lives forever.
    let _descriptor_tables = setup_system(image_handle, efi_system_table);
    spawn_global(net_apps_test());
    spawn_global(watchdog());
    run_system()
}

/// Runs the app that the first word of `args` names, and returns the
/// code that it has ended with.
async fn run_app(args: &[&str]) -> Result<i64> {
    let file = find_root_file(args[0]).ok_or("no such app")?;
    let app = LoadedApp::load(file.data())?;
    match AppTask::new(app, args)?.await? {
        AppExit::Exited(code) => Ok(code),
        AppExit::Exception(_) => Err("stopped by an exception"),
    }
}

/// Wait for DHCP, then run each app and compare how it has ended:
/// with 0 when it has done its work, and with 1 when it could not.
async fn net_apps_test() -> Result<()> {
    let deadline = global_timestamp() + DHCP_WAIT;
    while !nic::has_ip() {
        if global_timestamp() >= deadline {
            println!("net_apps: FAIL (DHCP timeout)");
            exit_qemu(QemuExitCode::Fail);
        }
        sleep(Duration::from_millis(100)).await;
    }
    for (args, code) in [
        // An address needs no DNS server.
        (&["dig", "10.0.2.100"][..], 0),
        // The names that end with ".example" are kept for documents
        // (RFC 6761), so no DNS server has an address for this one,
        // whether one can be reached or not.
        (&["dig", "wasabi.example"], 1),
        // The OS knows that a name that ends with ".invalid" does not
        // exist, and asks no DNS server about it.
        (&["dig", "wasabi.invalid"], 1),
        // default/hosts.txt has the address of this name, which is
        // the machine that runs QEMU.
        (&["dig", "host.test"], 0),
        // scripts/launch_qemu.sh hands every connection to
        // 10.0.2.100:80 to tools/http_test_server, which has a page
        // at /hello and answers anything else with the status 404.
        (&["httpget", "10.0.2.100", "80", "/hello"], 0),
        (&["httpget", "10.0.2.100", "80", "/nowhere"], 1),
        // The second connection above shows that the socket of the
        // OS is free again after an app has ended. Port 1 of the
        // machine that runs QEMU refuses the connection.
        (&["httpget", "10.0.2.2", "1"], 1),
    ] {
        match run_app(args).await {
            Ok(c) if c == code => {
                println!("net_apps: {args:?} -> {code}, as expected");
            }
            result => {
                println!("net_apps: FAIL ({args:?}: {result:?})");
                exit_qemu(QemuExitCode::Fail);
            }
        }
    }
    println!("net_apps: PASS");
    exit_qemu(QemuExitCode::Success);
}

/// Safety net: if no verdict is reached in time (e.g. boot stalls), fail
/// rather than letting QEMU run forever and hang `cargo test`.
async fn watchdog() -> Result<()> {
    sleep(WATCHDOG).await;
    println!("net_apps: FAIL (watchdog timeout)");
    exit_qemu(QemuExitCode::Fail);
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    wasabi::print::panic_print(format_args!("[net_apps] PANIC: {info:?}\n"));
    exit_qemu(QemuExitCode::Fail);
}
