use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use spin::Mutex;

use super::fpu::{self, FxSaveArea};
use super::memory::{alloc_zeroed_frame, map_page, PageFlags, PAGE_SIZE};
use super::pic::ticks;
use super::{skyhawk_context_switch, skyhawk_task_trampoline, InterruptFrame};

const MAX_TASKS: usize = 16;
const TIME_SLICE_TICKS: u64 = 2;

/// Each task slot reserves one unmapped guard page followed by four mapped stack pages.
const KSTACK_VA_BASE: u64 = 0xFFFF_9850_0000_0000;
const KSTACK_PAGES: usize = 4;
const KSTACK_SLOT_STRIDE: u64 = ((KSTACK_PAGES + 1) * PAGE_SIZE) as u64;

static NEXT_KSTACK_SLOT: AtomicUsize = AtomicUsize::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskState {
    Running,
    Ready,
    Sleeping,
    Blocked,
}

impl TaskState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Running => "RUNNING",
            Self::Ready => "READY",
            Self::Sleeping => "SLEEPING",
            Self::Blocked => "BLOCKED",
        }
    }
}

#[derive(Clone, Copy)]
pub struct TaskSnapshot {
    pub id: u32,
    pub name: &'static str,
    pub state: TaskState,
    pub switches: u64,
    pub guard_va: u64,
}

struct Task {
    id: u32,
    name: &'static str,
    state: TaskState,
    saved_rsp: u64,
    switches: u64,
    wake_tick: u64,
    fpu: FxSaveArea,
    guard_va: u64,
}

struct Scheduler {
    initialized: bool,
    tasks: [Option<Task>; MAX_TASKS],
    current: usize,
    count: usize,
    total_switches: u64,
    slice_remaining: u64,
}

const NONE_TASK: Option<Task> = None;

static SCHEDULER: Mutex<Scheduler> = Mutex::new(Scheduler {
    initialized: false,
    tasks: [NONE_TASK; MAX_TASKS],
    current: 0,
    count: 0,
    total_switches: 0,
    slice_remaining: TIME_SLICE_TICKS,
});

static PREEMPT_DISABLE: AtomicU32 = AtomicU32::new(0);
static PREEMPTIONS: AtomicU64 = AtomicU64::new(0);

#[inline]
pub fn preempt_disable() {
    PREEMPT_DISABLE.fetch_add(1, Ordering::Acquire);
}

#[inline]
pub fn preempt_enable() {
    PREEMPT_DISABLE.fetch_sub(1, Ordering::Release);
}

#[inline]
pub fn preemptions() -> u64 {
    PREEMPTIONS.load(Ordering::Relaxed)
}

pub fn init() {
    let mut sched = SCHEDULER.lock();
    if sched.initialized {
        return;
    }

    sched.tasks[0] = Some(Task {
        id: 0,
        name: "raven-shell",
        state: TaskState::Running,
        saved_rsp: 0,
        switches: 1,
        wake_tick: 0,
        fpu: fpu::clean_area(),
        guard_va: 0,
    });
    sched.current = 0;
    sched.count = 1;
    sched.total_switches = 0;
    sched.slice_remaining = TIME_SLICE_TICKS;
    sched.initialized = true;
}

pub fn spawn(name: &'static str, entry: fn(u64) -> !, arg: u64) -> Option<u32> {
    let (guard_va, stack_top_u64) = alloc_guarded_kstack()?;
    let stack_top = (stack_top_u64 as usize) & !0xF;
    let initial_rsp = (stack_top - 8 * 8) as u64;

    unsafe {
        let frame = initial_rsp as *mut u64;
        *frame.add(0) = 0;
        *frame.add(1) = 0;
        *frame.add(2) = arg;
        *frame.add(3) = entry as *const () as usize as u64;
        *frame.add(4) = 0;
        *frame.add(5) = 0;
        *frame.add(6) = 0x0000_0000_0000_0002;
        *frame.add(7) = skyhawk_task_trampoline as *const () as usize as u64;
    }

    let was_enabled = x86_64::instructions::interrupts::are_enabled();
    x86_64::instructions::interrupts::disable();

    let assigned_id = {
        let mut sched = SCHEDULER.lock();
        if !sched.initialized || sched.count >= MAX_TASKS {
            None
        } else {
            let slot = sched.tasks.iter().position(|t| t.is_none());
            if let Some(idx) = slot {
                let id = idx as u32;
                sched.tasks[idx] = Some(Task {
                    id,
                    name,
                    state: TaskState::Ready,
                    saved_rsp: initial_rsp,
                    switches: 0,
                    wake_tick: 0,
                    fpu: fpu::clean_area(),
                    guard_va,
                });
                sched.count += 1;
                Some(id)
            } else {
                None
            }
        }
    };

    if was_enabled {
        x86_64::instructions::interrupts::enable();
    }
    assigned_id
}

/// Reserve a slot, leave its first page unmapped, and map four zeroed RW-NX stack pages.
fn alloc_guarded_kstack() -> Option<(u64, u64)> {
    let slot = NEXT_KSTACK_SLOT.fetch_add(1, Ordering::SeqCst);
    if slot >= MAX_TASKS {
        return None;
    }

    let guard_va = KSTACK_VA_BASE + (slot as u64) * KSTACK_SLOT_STRIDE;
    let stack_flags = PageFlags::PRESENT | PageFlags::WRITABLE | PageFlags::NO_EXECUTE;

    // The unmapped low page faults immediately if a kernel stack grows downward too far.
    for p in 1..=KSTACK_PAGES {
        let va = guard_va + (p * PAGE_SIZE) as u64;
        let phys = alloc_zeroed_frame()?;
        map_page(va, phys, stack_flags).ok()?;
    }

    // The stack grows downward from the first byte above its four mapped pages.
    let stack_top = guard_va + KSTACK_SLOT_STRIDE;
    Some((guard_va, stack_top))
}

/// Count active scheduler tasks whose kernel stacks have an unmapped guard page.
pub fn guarded_stack_count() -> usize {
    let was_enabled = x86_64::instructions::interrupts::are_enabled();
    x86_64::instructions::interrupts::disable();
    let count = {
        let sched = SCHEDULER.lock();
        sched
            .tasks
            .iter()
            .flatten()
            .filter(|t| t.guard_va != 0)
            .count()
    };
    if was_enabled {
        x86_64::instructions::interrupts::enable();
    }
    count
}

enum OutgoingState {
    Ready,
    Sleeping(u64),
    Blocked,
}

fn perform_switch(next_cur_state: OutgoingState) -> bool {
    let switch_pair: Option<(*mut u64, u64, *mut u8, *const u8)> = {
        let mut sched = SCHEDULER.lock();
        if !sched.initialized || sched.count <= 1 {
            None
        } else {
            let now = ticks();
            for slot in sched.tasks.iter_mut().flatten() {
                if slot.state == TaskState::Sleeping && now >= slot.wake_tick {
                    slot.state = TaskState::Ready;
                }
            }

            let cur = sched.current;
            if let Some(t) = sched.tasks[cur].as_mut() {
                match next_cur_state {
                    OutgoingState::Ready => t.state = TaskState::Ready,
                    OutgoingState::Sleeping(wake) => {
                        t.state = TaskState::Sleeping;
                        t.wake_tick = wake;
                    }
                    OutgoingState::Blocked => t.state = TaskState::Blocked,
                }
            }

            let mut next_idx = None;
            for step in 1..=MAX_TASKS {
                let idx = (cur + step) % MAX_TASKS;
                if let Some(t) = sched.tasks[idx].as_ref() {
                    if t.state == TaskState::Ready {
                        next_idx = Some(idx);
                        break;
                    }
                }
            }

            match next_idx {
                Some(next) if next != cur => {
                    sched.current = next;
                    sched.total_switches += 1;
                    sched.slice_remaining = TIME_SLICE_TICKS;
                    let fpu_on = fpu::is_enabled();
                    let (new_rsp, new_fpu_ptr) = {
                        let nt = sched.tasks[next].as_mut().unwrap();
                        nt.state = TaskState::Running;
                        nt.switches += 1;
                        let ptr = if fpu_on {
                            nt.fpu.as_ptr()
                        } else {
                            core::ptr::null()
                        };
                        (nt.saved_rsp, ptr)
                    };
                    let (old_rsp_ptr, old_fpu_ptr) = {
                        let ct = sched.tasks[cur].as_mut().unwrap();
                        let ptr = if fpu_on {
                            ct.fpu.as_mut_ptr()
                        } else {
                            core::ptr::null_mut()
                        };
                        (&mut ct.saved_rsp as *mut u64, ptr)
                    };
                    Some((old_rsp_ptr, new_rsp, old_fpu_ptr, new_fpu_ptr))
                }
                Some(same) => {
                    if let Some(t) = sched.tasks[same].as_mut() {
                        t.state = TaskState::Running;
                    }
                    None
                }
                None => None,
            }
        }
    };

    if let Some((old_rsp_ptr, new_rsp, old_fpu_ptr, new_fpu_ptr)) = switch_pair {
        unsafe {
            skyhawk_context_switch(old_rsp_ptr, new_rsp, old_fpu_ptr, new_fpu_ptr);
        }
        true
    } else {
        false
    }
}

pub fn on_apic_timer_tick(frame: &InterruptFrame) {
    if (frame.cs & 3) != 0 {
        return;
    }
    if PREEMPT_DISABLE.load(Ordering::Acquire) != 0 {
        return;
    }

    let switch_pair: Option<(*mut u64, u64, *mut u8, *const u8)> = {
        let Some(mut sched) = SCHEDULER.try_lock() else {
            return;
        };
        if !sched.initialized || sched.count <= 1 {
            return;
        }

        let now = ticks();
        for slot in sched.tasks.iter_mut().flatten() {
            if slot.state == TaskState::Sleeping && now >= slot.wake_tick {
                slot.state = TaskState::Ready;
            }
        }

        if sched.slice_remaining > 1 {
            sched.slice_remaining -= 1;
            return;
        }
        sched.slice_remaining = TIME_SLICE_TICKS;

        let cur = sched.current;
        let mut next_idx = None;
        for step in 1..=MAX_TASKS {
            let idx = (cur + step) % MAX_TASKS;
            if idx == cur {
                continue;
            }
            if let Some(t) = sched.tasks[idx].as_ref() {
                if t.state == TaskState::Ready {
                    next_idx = Some(idx);
                    break;
                }
            }
        }

        if let Some(next) = next_idx {
            if let Some(ct) = sched.tasks[cur].as_mut() {
                if ct.state == TaskState::Running {
                    ct.state = TaskState::Ready;
                }
            }
            sched.current = next;
            sched.total_switches += 1;
            PREEMPTIONS.fetch_add(1, Ordering::Relaxed);

            let fpu_on = fpu::is_enabled();
            let (new_rsp, new_fpu_ptr) = {
                let nt = sched.tasks[next].as_mut().unwrap();
                nt.state = TaskState::Running;
                nt.switches += 1;
                let ptr = if fpu_on {
                    nt.fpu.as_ptr()
                } else {
                    core::ptr::null()
                };
                (nt.saved_rsp, ptr)
            };
            let (old_rsp_ptr, old_fpu_ptr) = {
                let ct = sched.tasks[cur].as_mut().unwrap();
                let ptr = if fpu_on {
                    ct.fpu.as_mut_ptr()
                } else {
                    core::ptr::null_mut()
                };
                (&mut ct.saved_rsp as *mut u64, ptr)
            };
            Some((old_rsp_ptr, new_rsp, old_fpu_ptr, new_fpu_ptr))
        } else {
            None
        }
    };

    if let Some((old_rsp_ptr, new_rsp, old_fpu_ptr, new_fpu_ptr)) = switch_pair {
        unsafe {
            skyhawk_context_switch(old_rsp_ptr, new_rsp, old_fpu_ptr, new_fpu_ptr);
        }
    }
}

pub fn yield_now() {
    let was_enabled = x86_64::instructions::interrupts::are_enabled();
    x86_64::instructions::interrupts::disable();
    let _ = perform_switch(OutgoingState::Ready);
    if was_enabled {
        x86_64::instructions::interrupts::enable();
    }
}

pub fn sleep_ticks(delay_ticks: u64) {
    let wake_at = ticks().saturating_add(delay_ticks.max(1));
    loop {
        let was_enabled = x86_64::instructions::interrupts::are_enabled();
        x86_64::instructions::interrupts::disable();
        let switched = perform_switch(OutgoingState::Sleeping(wake_at));
        if was_enabled {
            x86_64::instructions::interrupts::enable();
        }

        if ticks() >= wake_at {
            let was_en = x86_64::instructions::interrupts::are_enabled();
            x86_64::instructions::interrupts::disable();
            {
                let mut sched = SCHEDULER.lock();
                let cur = sched.current;
                if let Some(t) = sched.tasks[cur].as_mut() {
                    t.state = TaskState::Running;
                }
            }
            if was_en {
                x86_64::instructions::interrupts::enable();
            }
            return;
        }

        if !switched {
            x86_64::instructions::hlt();
        }
    }
}

pub fn block_current() {
    loop {
        let was_enabled = x86_64::instructions::interrupts::are_enabled();
        x86_64::instructions::interrupts::disable();
        let switched = perform_switch(OutgoingState::Blocked);
        let is_running = {
            let sched = SCHEDULER.lock();
            sched.tasks[sched.current]
                .as_ref()
                .map(|t| t.state == TaskState::Running)
                .unwrap_or(false)
        };
        if was_enabled {
            x86_64::instructions::interrupts::enable();
        }

        if is_running {
            return;
        }
        if !switched {
            x86_64::instructions::hlt();
        }
    }
}

pub fn wake(pid: u32) {
    let idx = pid as usize;
    if idx >= MAX_TASKS {
        return;
    }

    let was_enabled = x86_64::instructions::interrupts::are_enabled();
    x86_64::instructions::interrupts::disable();
    {
        let mut sched = SCHEDULER.lock();
        if let Some(t) = sched.tasks[idx].as_mut() {
            if t.state == TaskState::Blocked || t.state == TaskState::Sleeping {
                t.state = TaskState::Ready;
            }
        }
    }
    if was_enabled {
        x86_64::instructions::interrupts::enable();
    }
}

pub fn snapshot() -> (Vec<TaskSnapshot>, u64) {
    let was_enabled = x86_64::instructions::interrupts::are_enabled();
    x86_64::instructions::interrupts::disable();

    let result = {
        let sched = SCHEDULER.lock();
        let mut list = Vec::with_capacity(sched.count);
        for t in sched.tasks.iter().flatten() {
            list.push(TaskSnapshot {
                id: t.id,
                name: t.name,
                state: t.state,
                switches: t.switches,
                guard_va: t.guard_va,
            });
        }
        (list, sched.total_switches)
    };

    if was_enabled {
        x86_64::instructions::interrupts::enable();
    }
    result
}
