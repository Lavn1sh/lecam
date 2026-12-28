use std::{
    ops::{Deref, DerefMut},
    sync::{Arc, Weak},
    time::Duration,
};

use parking_lot::Mutex;

use crate::format::FrameFormat;

struct FramePoolInner {
    buffers: Mutex<Vec<Vec<u8>>>,
    max_buffers: usize,
}

/// Recycling byte-buffer pool to prevent per-frame heap allocations along the capture pipeline.
#[derive(Clone)]
pub struct FramePool {
    inner: Arc<FramePoolInner>,
}

impl FramePool {
    pub fn new(max_buffers: usize) -> Self {
        Self {
            inner: Arc::new(FramePoolInner {
                buffers: Mutex::new(Vec::with_capacity(max_buffers)),
                max_buffers,
            }),
        }
    }

    pub fn acquire(&self, len: usize) -> PooledBuf {
        let mut buf = self
            .inner
            .buffers
            .lock()
            .pop()
            .unwrap_or_else(|| Vec::with_capacity(len));
        buf.resize(len, 0);
        PooledBuf {
            buf,
            pool: Arc::downgrade(&self.inner),
        }
    }

    pub fn acquire_from_slice(&self, slice: &[u8]) -> PooledBuf {
        let mut buf = self
            .inner
            .buffers
            .lock()
            .pop()
            .unwrap_or_else(|| Vec::with_capacity(slice.len()));
        buf.clear();
        buf.extend_from_slice(slice);
        PooledBuf {
            buf,
            pool: Arc::downgrade(&self.inner),
        }
    }

    pub fn available_count(&self) -> usize {
        self.inner.buffers.lock().len()
    }
}

impl Default for FramePool {
    fn default() -> Self {
        Self::new(16)
    }
}

pub struct PooledBuf {
    buf: Vec<u8>,
    pool: Weak<FramePoolInner>,
}

impl PooledBuf {
    pub fn from_vec_unpooled(buf: Vec<u8>) -> Self {
        Self {
            buf,
            pool: Weak::new(),
        }
    }

    pub fn as_mut_vec(&mut self) -> &mut Vec<u8> {
        &mut self.buf
    }

    pub fn len(&self) -> usize {
        self.buf.len()
    }

    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }
}

impl Clone for PooledBuf {
    fn clone(&self) -> Self {
        if let Some(inner) = self.pool.upgrade() {
            let mut next = inner
                .buffers
                .lock()
                .pop()
                .unwrap_or_else(|| Vec::with_capacity(self.buf.len()));
            next.clear();
            next.extend_from_slice(&self.buf);
            Self {
                buf: next,
                pool: self.pool.clone(),
            }
        } else {
            Self {
                buf: self.buf.clone(),
                pool: Weak::new(),
            }
        }
    }
}

impl std::fmt::Debug for PooledBuf {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PooledBuf")
            .field("len", &self.buf.len())
            .field("capacity", &self.buf.capacity())
            .finish()
    }
}

impl Deref for PooledBuf {
    type Target = [u8];

    fn deref(&self) -> &Self::Target {
        &self.buf
    }
}

impl DerefMut for PooledBuf {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.buf
    }
}

impl Drop for PooledBuf {
    fn drop(&mut self) {
        if self.buf.capacity() == 0 {
            return;
        }
        if let Some(inner) = self.pool.upgrade() {
            let mut guard = inner.buffers.lock();
            if guard.len() < inner.max_buffers {
                let mut recycled = std::mem::take(&mut self.buf);
                recycled.clear();
                guard.push(recycled);
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct Frame {
    pub format: FrameFormat,
    pub data: PooledBuf,
    pub ts: Duration,
    pub seq: u64,
}
