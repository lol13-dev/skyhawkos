use alloc::boxed::Box;
use alloc::vec;
use alloc::vec::Vec;
use spin::Mutex;

use super::fpu::{self, FxSaveArea};
use super::memory::kernel_cr3;
use super::pic::ticks;
use super::{skyhawk_context_switch, skyhawk_task_trampoline};

const MAX_TASKS: usize = 16;
const TASK_STACK_SIZE: usize = 16 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskState {
    Running,
    Ready,
    Sleeping,
}

impl TaskState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Running => "RUNNING",
            Self::Ready => "READY",
            Self::Sleeping => "SLEEPING",
        }
    }
}

#[derive(Clone, Copy)]
pub struct TaskSnapshot {
    pub id: u32,
    pub name: &'static str,
    pub state: TaskState,
    pub cr3_phys: u64,
    pub switches: u64,
}

struct Task {
    id: u32,
    name: &'static str,
    state: TaskState,
    saved_rsp: u64,
    cr3_phys: u64,
    switches: u64,
    wake_tick: u64,
    fpu: FxSaveArea,
    _stack: Option<Box<[u8]>>,
}

struct Scheduler {
    initialized: bool,
    tasks: [Option<Task>; MAX_TASKS],
    current: usize,
    count: usize,
    total_switches: u64,
}

const NONE_TASK: Option<Task> = None;

static SCHEDULER: Mutex<Scheduler> = Mutex::new(Scheduler {
    initialized: false,
    tasks: [NONE_TASK; MAX_TASKS],
    current: 0,
    count: 0,
    total_switches: 0,
});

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
        cr3_phys: kernel_cr3(),
        switches: 1,
        wake_tick: 0,
        fpu: fpu::clean_area(),
        _stack: None,
    });
    sched.current = 0;
    sched.count = 1;
    sched.total_switches = 0;
    sched.initialized = true;
}

pub fn spawn(name: &'static str, entry: fn(u64) -> !, arg: u64) -> Option<u32> {
    let mut stack = vec![0u8; TASK_STACK_SIZE].into_boxed_slice();
    let stack_base = stack.as_mut_ptr() as usize;
    let stack_top = (stack_base + TASK_STACK_SIZE) & !0xF;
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
                    cr3_phys: kernel_cr3(),
                    switches: 0,
                    wake_tick: 0,
                    fpu: fpu::clean_area(),
                    _stack: Some(stack),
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

fn perform_switch(sleep_until: Option<u64>) -> bool {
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
            if let Some(wake) = sleep_until {
                if let Some(t) = sched.tasks[cur].as_mut() {
                    t.state = TaskState::Sleeping;
                    t.wake_tick = wake;
                }
            } else if let Some(t) = sched.tasks[cur].as_mut() {
                t.state = TaskState::Ready;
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

pub fn yield_now() {
    let was_enabled = x86_64::instructions::interrupts::are_enabled();
    x86_64::instructions::interrupts::disable();
    let _ = perform_switch(None);
    if was_enabled {
        x86_64::instructions::interrupts::enable();
    }
}

pub fn sleep_ticks(delay_ticks: u64) {
    let wake_at = ticks().saturating_add(delay_ticks.max(1));
    loop {
        let was_enabled = x86_64::instructions::interrupts::are_enabled();
        x86_64::instructions::interrupts::disable();
        let switched = perform_switch(Some(wake_at));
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
                cr3_phys: t.cr3_phys,
                switches: t.switches,
            });
        }
        (list, sched.total_switches)
    };

    if was_enabled {
        x86_64::instructions::interrupts::enable();
    }
    result
}
