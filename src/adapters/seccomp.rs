//! System call filter for what Landlock does not restrict on the supported kernels: kinds of
//! sockets, other processes, shared kernel objects and file metadata.

pub use arch::Filter;

#[cfg(any(
    all(target_arch = "x86_64", target_pointer_width = "64"),
    all(target_arch = "aarch64", target_endian = "little"),
))]
mod arch {
    use anyhow::{Context, Result};
    use libc::{
        c_int, c_long, sock_filter, BPF_ABS, BPF_ALU, BPF_AND, BPF_JEQ, BPF_JGE, BPF_JMP, BPF_JSET,
        BPF_K, BPF_LD, BPF_RET, BPF_W, SECCOMP_RET_ALLOW, SECCOMP_RET_ERRNO,
        SECCOMP_RET_KILL_PROCESS,
    };
    use std::{io, mem::offset_of};

    // Values of AUDIT_ARCH_X86_64 and AUDIT_ARCH_AARCH64 in linux/audit.h.
    #[cfg(target_arch = "x86_64")]
    const NATIVE_ARCH: u32 = 0xC000_003E;
    #[cfg(target_arch = "aarch64")]
    const NATIVE_ARCH: u32 = 0xC000_00B7;

    /// x32 calls share the x86_64 audit architecture but set this bit. No aarch64 call uses it.
    const X32_BIT: u32 = 0x4000_0000;

    /// The first call that these rules were not written for: setxattrat, followed by more calls
    /// that change metadata by path. New calls have the same number on both architectures.
    const FIRST_UNKNOWN: u32 = 463;

    const DENY: u32 = SECCOMP_RET_ERRNO | libc::EPERM as u32;
    /// Makes programs fall back to an older call.
    const MISSING: u32 = SECCOMP_RET_ERRNO | libc::ENOSYS as u32;

    // Missing in libc. From asm-generic/fcntl.h and asm-generic/sockios.h.
    const F_SETOWN_EX: c_int = 15;
    const FIOSETOWN: u32 = 0x8901;
    const SIOCSPGRP: u32 = 0x8902;
    // From linux/fs.h and linux/fsverity.h, for 64-bit processes.
    const FS_IOC_SETFLAGS: u32 = 0x4008_6602;
    const FS_IOC_FSSETXATTR: u32 = 0x401C_5820;
    const FS_IOC_ENABLE_VERITY: u32 = 0x4080_6685;

    const DENIED: &[&[c_long]] = &[
        OTHER_PROCESSES,
        SHARED_OBJECTS,
        KERNEL_INTERFACES,
        NAMESPACES_AND_MOUNTS,
        FILE_METADATA,
        #[cfg(target_arch = "x86_64")]
        LEGACY_FILE_METADATA,
    ];

    const OTHER_PROCESSES: &[c_long] = &[
        libc::SYS_ptrace,
        libc::SYS_process_vm_readv,
        libc::SYS_process_vm_writev,
        libc::SYS_pidfd_open,
        libc::SYS_pidfd_getfd,
        libc::SYS_pidfd_send_signal,
        libc::SYS_kcmp,
        libc::SYS_tkill,
        libc::SYS_rt_sigqueueinfo,
        libc::SYS_rt_tgsigqueueinfo,
        libc::SYS_setpriority,
        libc::SYS_ioprio_set,
        libc::SYS_sched_setscheduler,
        libc::SYS_sched_setparam,
        libc::SYS_sched_setattr,
        // The runner kills the process group, so nothing may leave it.
        libc::SYS_setsid,
    ];

    const SHARED_OBJECTS: &[c_long] = &[
        libc::SYS_shmget,
        libc::SYS_shmat,
        libc::SYS_shmdt,
        libc::SYS_shmctl,
        libc::SYS_semget,
        libc::SYS_semop,
        libc::SYS_semtimedop,
        libc::SYS_semctl,
        libc::SYS_msgget,
        libc::SYS_msgsnd,
        libc::SYS_msgrcv,
        libc::SYS_msgctl,
        libc::SYS_mq_open,
        libc::SYS_mq_unlink,
        libc::SYS_mq_timedsend,
        libc::SYS_mq_timedreceive,
        libc::SYS_mq_notify,
        libc::SYS_mq_getsetattr,
        libc::SYS_add_key,
        libc::SYS_request_key,
        libc::SYS_keyctl,
    ];

    const KERNEL_INTERFACES: &[c_long] = &[
        // io_uring creates and uses sockets without making the calls checked below.
        libc::SYS_io_uring_setup,
        libc::SYS_io_uring_enter,
        libc::SYS_io_uring_register,
        libc::SYS_bpf,
        libc::SYS_perf_event_open,
        libc::SYS_userfaultfd,
        // Landlock covers only TCP here: an end of a local pair could take an abstract name, and
        // listening on an unbound socket picks a port.
        libc::SYS_bind,
        libc::SYS_listen,
    ];

    const NAMESPACES_AND_MOUNTS: &[c_long] = &[
        libc::SYS_unshare,
        libc::SYS_setns,
        libc::SYS_mount,
        libc::SYS_umount2,
        libc::SYS_pivot_root,
        libc::SYS_open_tree,
        libc::SYS_move_mount,
        libc::SYS_fsopen,
        libc::SYS_fsconfig,
        libc::SYS_fsmount,
        libc::SYS_fspick,
        libc::SYS_mount_setattr,
    ];

    const FILE_METADATA: &[c_long] = &[
        libc::SYS_fchmodat,
        libc::SYS_fchmodat2,
        libc::SYS_fchown,
        libc::SYS_fchownat,
        libc::SYS_setxattr,
        libc::SYS_lsetxattr,
        libc::SYS_fsetxattr,
        libc::SYS_removexattr,
        libc::SYS_lremovexattr,
        libc::SYS_fremovexattr,
    ];

    #[cfg(target_arch = "x86_64")]
    const LEGACY_FILE_METADATA: &[c_long] = &[
        libc::SYS_chmod,
        libc::SYS_chown,
        libc::SYS_lchown,
        libc::SYS_utime,
        libc::SYS_utimes,
        libc::SYS_futimesat,
    ];

    /// Calls allowed only when all their checks pass.
    const CHECKED: &[(c_long, &[Check])] = &[
        (
            libc::SYS_socket,
            &[
                Check::OneOf(0, &[value(libc::AF_INET), value(libc::AF_INET6)]),
                STREAM,
                Check::OneOf(2, &[value(0), value(libc::IPPROTO_TCP)]),
            ],
        ),
        // Either end of a datagram pair can address any other Unix socket. Stream pairs stay
        // connected to each other.
        (
            libc::SYS_socketpair,
            &[Check::OneOf(0, &[value(libc::AF_UNIX)]), STREAM],
        ),
        // Fast Open connects while sending, which skips Landlock's check of the port.
        (libc::SYS_sendto, &[Check::NoBits(3, FAST_OPEN)]),
        (libc::SYS_sendmsg, &[Check::NoBits(2, FAST_OPEN)]),
        (libc::SYS_sendmmsg, &[Check::NoBits(3, FAST_OPEN)]),
        (
            libc::SYS_kill,
            &[Check::OneOf(0, &[value(0), Value::OwnPid, Value::OwnGroup])],
        ),
        (libc::SYS_tgkill, &[Check::OneOf(0, &[Value::OwnPid])]),
        (libc::SYS_prlimit64, &[CALLER]),
        (libc::SYS_sched_setaffinity, &[CALLER]),
        // Without a path the call changes the times of an open file, as futimens does.
        (libc::SYS_utimensat, &[Check::Null(1)]),
        // F_SETOWN, FIOSETOWN and their variants make the kernel signal the process they name.
        (
            libc::SYS_fcntl,
            &[Check::NoneOf(
                1,
                &[libc::F_SETOWN as u32, F_SETOWN_EX as u32],
            )],
        ),
        (
            libc::SYS_ioctl,
            &[Check::NoneOf(
                1,
                &[
                    FIOSETOWN,
                    SIOCSPGRP,
                    libc::TIOCSTI as u32,
                    libc::TIOCLINUX as u32,
                    // These change a file even through a read-only descriptor.
                    FS_IOC_SETFLAGS,
                    FS_IOC_FSSETXATTR,
                    FS_IOC_ENABLE_VERITY,
                ],
            )],
        ),
        (libc::SYS_clone, &[Check::NoBits(0, CLONE_FLAGS)]),
    ];

    const STREAM: Check = Check::OneOfMasked(1, 0xf, &[value(libc::SOCK_STREAM)]);
    const CALLER: Check = Check::OneOf(0, &[value(0), Value::OwnPid]);
    const FAST_OPEN: u32 = libc::MSG_FASTOPEN as u32;
    /// New namespaces, and children that the coordinator would have to reap.
    const CLONE_FLAGS: u32 = (libc::CLONE_PARENT
        | libc::CLONE_NEWNS
        | libc::CLONE_NEWCGROUP
        | libc::CLONE_NEWUTS
        | libc::CLONE_NEWIPC
        | libc::CLONE_NEWUSER
        | libc::CLONE_NEWPID
        | libc::CLONE_NEWNET) as u32;

    /// A condition on the argument with the given index. Except for `Null`, the kernel reads the
    /// arguments checked here as 32-bit integers, so only their low half is compared.
    enum Check {
        OneOf(usize, &'static [Value]),
        /// Compares only the bits in the mask.
        OneOfMasked(usize, u32, &'static [Value]),
        NoneOf(usize, &'static [u32]),
        NoBits(usize, u32),
        /// The argument is a null pointer.
        Null(usize),
    }

    #[derive(Clone, Copy)]
    enum Value {
        Is(u32),
        /// The PID of the process that installs the filter. Its descendants inherit the number.
        OwnPid,
        /// That PID negated, which names the group that the process leads.
        OwnGroup,
    }

    const fn value(number: c_int) -> Value {
        Value::Is(number as u32)
    }

    const NUMBER: usize = offset_of!(libc::seccomp_data, nr);
    const ARCH: usize = offset_of!(libc::seccomp_data, arch);

    /// Offset of the low half of an argument. The high half follows it.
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
    const ANY_BIT: u32 = BPF_JMP | BPF_JSET | BPF_K;

    pub struct Filter {
        program: Vec<sock_filter>,
        /// Instructions that compare with the PID of the child, which exists only after the fork.
        own: Vec<(usize, Value)>,
    }

    impl Filter {
        /// Builds the filter and checks that the kernel supports it.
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
            Ok(Self::build())
        }

        /// The number of the call stays loaded until its own rule, which always returns.
        fn build() -> Self {
            let mut filter = Self {
                program: vec![
                    load(ARCH),
                    jump(EQUAL, NATIVE_ARCH, 1, 0),
                    give(SECCOMP_RET_KILL_PROCESS),
                    load(NUMBER),
                    jump(AT_LEAST, X32_BIT, 0, 1),
                    give(SECCOMP_RET_KILL_PROCESS),
                    jump(AT_LEAST, FIRST_UNKNOWN, 0, 1),
                    give(MISSING),
                    // Its flags are in memory, which a filter cannot read.
                    jump(EQUAL, libc::SYS_clone3 as u32, 0, 1),
                    give(MISSING),
                ],
                own: vec![],
            };
            for &call in DENIED.iter().copied().flatten() {
                filter
                    .program
                    .extend([jump(EQUAL, call as u32, 0, 1), give(DENY)]);
            }
            // An errno of zero skips the call and reports success. Refusing setpgid breaks
            // programs that start helpers in their own group; ignoring it keeps them in ours.
            filter.program.extend([
                jump(EQUAL, libc::SYS_setpgid as u32, 0, 1),
                give(SECCOMP_RET_ERRNO),
            ]);
            for &(call, checks) in CHECKED {
                let start = filter.program.len();
                filter.program.push(jump(EQUAL, call as u32, 0, 0));
                for check in checks {
                    filter.check(check);
                }
                filter.program.push(give(SECCOMP_RET_ALLOW));
                let rule = filter.program.len() - start - 1;
                filter.program[start].jf = rule.try_into().expect("a rule fits in one jump");
            }
            filter.program.push(give(SECCOMP_RET_ALLOW));
            filter
        }

        /// Appends instructions that deny the call unless `check` passes.
        fn check(&mut self, check: &Check) {
            match *check {
                Check::OneOf(index, values) => {
                    self.program.push(load(argument(index)));
                    self.one_of(values);
                }
                Check::OneOfMasked(index, mask, values) => {
                    self.program.push(load(argument(index)));
                    self.program
                        .push(statement(BPF_ALU | BPF_AND | BPF_K, mask));
                    self.one_of(values);
                }
                Check::NoneOf(index, values) => {
                    self.program.push(load(argument(index)));
                    for &value in values {
                        self.program.extend([jump(EQUAL, value, 0, 1), give(DENY)]);
                    }
                }
                Check::NoBits(index, bits) => self.program.extend([
                    load(argument(index)),
                    jump(ANY_BIT, bits, 0, 1),
                    give(DENY),
                ]),
                Check::Null(index) => {
                    for half in [argument(index), argument(index) + 4] {
                        self.program
                            .extend([load(half), jump(EQUAL, 0, 1, 0), give(DENY)]);
                    }
                }
            }
        }

        fn one_of(&mut self, values: &[Value]) {
            for (index, &value) in values.iter().enumerate() {
                let k = match value {
                    Value::Is(number) => number,
                    Value::OwnPid | Value::OwnGroup => {
                        self.own.push((self.program.len(), value));
                        0
                    }
                };
                let past_deny = (values.len() - index) as u8;
                self.program.push(jump(EQUAL, k, past_deny, 0));
            }
            self.program.push(give(DENY));
        }

        /// Filters the calling thread for good. Needs no_new_privs. Async-signal-safe.
        pub fn install(&mut self) -> io::Result<()> {
            // SAFETY: plain system call without pointers.
            let pid = unsafe { libc::getpid() };
            for &(index, value) in &self.own {
                self.program[index].k = match value {
                    Value::Is(number) => number,
                    Value::OwnPid => pid as u32,
                    Value::OwnGroup => -pid as u32,
                };
            }
            let program = libc::sock_fprog {
                len: self.program.len() as u16,
                filter: self.program.as_mut_ptr(),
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

        pub fn install(&mut self) -> std::io::Result<()> {
            Err(std::io::ErrorKind::Unsupported.into())
        }
    }
}
