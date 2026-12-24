use crate::error;
use crate::x86::leave_user_mode;
use crate::x86::AppExit;

// An app puts one of these numbers into RDX and runs SYSCALL. The
// arguments are in RSI, RDI, R8, R9 and R10, and the result comes
// back in RAX.
pub const SYSCALL_EXIT: u64 = 0;

fn sys_exit(args: &[u64; 5]) -> ! {
    leave_user_mode(AppExit::Exited(args[0] as i64))
}

pub fn handle_syscall(op: u64, args: &[u64; 5]) -> u64 {
    match op {
        SYSCALL_EXIT => sys_exit(args),
        op => {
            error!("syscall: unknown number {op}");
            // No system call returns this on success, so an app that
            // checks the result notices.
            u64::MAX
        }
    }
}
