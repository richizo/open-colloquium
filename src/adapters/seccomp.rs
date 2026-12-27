//! System call filter that keeps a child from reaching local daemons through Unix sockets,
//! which Landlock does not restrict on the supported kernels.

pub use arch::Filter;

#[cfg(any(
    all(target_arch = "x86_64", target_pointer_width = "64"),
    all(target_arch = "aarch64", target_endian = "little"),
))]
mod arch {
    use anyhow::{Context, Result};
    use libc::{
        sock_filter, BPF_ABS, BPF_ALU, BPF_AND, BPF_JEQ, BPF_JGE, BPF_JMP, BPF_K, BPF_LD, BPF_RET,
        BPF_W, SECCOMP_RET_ALLOW, SECCOMP_RET_ERRNO, SECCOMP_RET_KILL_PROCESS,
    };
    use std::{io, mem::offset_of};

    // Values of AUDIT_ARCH_X86_64 and AUDIT_ARCH_AARCH64 in linux/audit.h.
    #[cfg(target_arch = "x86_64")]
    const NATIVE_ARCH: u32 = 0xC000_003E;
    #[cfg(target_arch = "aarch64")]
    const NATIVE_ARCH: u32 = 0xC000_00B7;

    /// x32 calls share the x86_64 audit architecture but set this bit. No aarch64 call uses it.
    const X32_BIT: u32 = 0x4000_0000;
    const SOCK_TYPE_MASK: u32 = 0xf;
    const DENY: u32 = SECCOMP_RET_ERRNO | libc::EACCES as u32;

    const NUMBER: usize = offset_of!(libc::seccomp_data, nr);
    const ARCH: usize = offset_of!(libc::seccomp_data, arch);

    /// Offset of the low half of an argument. The kernel reads these arguments as 32-bit
    /// integers, so the high half has no effect.
    const fn argument(index: usize) -> usize {
        offset_of!(libc::seccomp_data, args) + index * 8
    }

    const fn load(offset: usize) -> sock_filter {
        statement(BPF_LD | BPF_W | BPF_ABS, offset as u32)
    }

    const fn give(action: u32) -> sock_filter {
        statement(BPF_RET | BPF_K, action)
    }

    const fn statement(code: u32, k: u32) -> sock_filter {
        jump(code, k, 0, 0)
    }

    /// Skips `jt` instructions when the comparison holds and `jf` when it does not.
    const fn jump(code: u32, k: u32, jt: u8, jf: u8) -> sock_filter {
        sock_filter {
            code: code as u16,
            jt,
            jf,
            k,
        }
    }

    const EQUAL: u32 = BPF_JMP | BPF_JEQ | BPF_K;
    const AT_LEAST: u32 = BPF_JMP | BPF_JGE | BPF_K;

    static PROGRAM: [sock_filter; 21] = [
        load(ARCH),
        jump(EQUAL, NATIVE_ARCH, 1, 0),
        give(SECCOMP_RET_KILL_PROCESS),
        load(NUMBER),
        jump(AT_LEAST, X32_BIT, 0, 1),
        give(SECCOMP_RET_KILL_PROCESS),
        // io_uring creates sockets without making the calls checked below.
        jump(EQUAL, libc::SYS_io_uring_setup as u32, 0, 1),
        give(DENY),
        jump(EQUAL, libc::SYS_socket as u32, 0, 3),
        load(argument(0)),
        jump(EQUAL, libc::AF_UNIX as u32, 0, 9),
        give(DENY),
        jump(EQUAL, libc::SYS_socketpair as u32, 0, 7),
        load(argument(0)),
        jump(EQUAL, libc::AF_UNIX as u32, 0, 5),
        // Either end of a datagram pair can still address any other Unix socket. Stream pairs
        // stay connected to each other. The kernel treats SOCK_RAW as a datagram here.
        load(argument(1)),
        statement(BPF_ALU | BPF_AND | BPF_K, SOCK_TYPE_MASK),
        jump(EQUAL, libc::SOCK_DGRAM as u32, 1, 0),
        jump(EQUAL, libc::SOCK_RAW as u32, 0, 1),
        give(DENY),
        give(SECCOMP_RET_ALLOW),
    ];

    /// Proof that the kernel supports the filter.
    pub struct Filter(());

    impl Filter {
        pub fn new() -> Result<Self> {
            let action = SECCOMP_RET_KILL_PROCESS;
            // SAFETY: the kernel only reads `action`, which outlives the call.
            let result = unsafe {
                libc::syscall(
                    libc::SYS_seccomp,
                    libc::SECCOMP_GET_ACTION_AVAIL,
                    0,
                    &action as *const u32,
                )
            };
            if result != 0 {
                return Err(io::Error::last_os_error())
                    .context("This kernel cannot filter system calls");
            }
            Ok(Self(()))
        }

        /// Filters the calling thread for good. Needs no_new_privs. Async-signal-safe.
        pub fn install(&self) -> io::Result<()> {
            let program = libc::sock_fprog {
                len: PROGRAM.len() as u16,
                filter: PROGRAM.as_ptr().cast_mut(),
            };
            // SAFETY: the kernel copies the program and does not write to it.
            let result = unsafe {
                libc::prctl(
                    libc::PR_SET_SECCOMP,
                    libc::SECCOMP_MODE_FILTER as libc::c_ulong,
                    &program as *const libc::sock_fprog,
                )
            };
            if result != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }
    }
}

#[cfg(not(any(
    all(target_arch = "x86_64", target_pointer_width = "64"),
    all(target_arch = "aarch64", target_endian = "little"),
)))]
mod arch {
    pub struct Filter(());

    impl Filter {
        pub fn new() -> anyhow::Result<Self> {
            anyhow::bail!("The system call filter supports only x86_64 and aarch64")
        }

        pub fn install(&self) -> std::io::Result<()> {
            Err(std::io::ErrorKind::Unsupported.into())
        }
    }
}
