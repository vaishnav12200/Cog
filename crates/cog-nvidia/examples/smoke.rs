//! Explicit hardware validation; never runs as a default workspace test.
use cog_backend::{GpuBackend, VectorAdd, MAX_VECTOR_ELEMENTS};
use cog_core::{CogError, TenantId};
use cog_mem::MemoryManager;
use cog_nvidia::NvidiaBackend;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let backend = NvidiaBackend::new(0, 1024 * 1024)?;
    // Exercise the documented Send contract and backend checks independently of
    // the memory manager, then transfer ownership back to this thread.
    let backend = std::thread::spawn(
        move || -> Result<NvidiaBackend, cog_backend::BackendError> {
            let mut backend = backend;
            let owner = TenantId(10);
            let id = backend.alloc(owner, 8)?;
            backend.scrub(owner, id)?;
            assert!(backend.read(TenantId(11), id, 0, 1).is_err());
            assert!(backend.write(TenantId(11), id, 0, &[1]).is_err());
            assert!(backend.free(TenantId(11), id).is_err());
            assert!(backend.read(owner, id, u64::MAX, 8).is_err());
            assert!(backend.alloc(owner, 1024 * 1024 + 1).is_err());
            backend.scrub(owner, id)?;
            backend.free(owner, id)?;
            assert!(backend.read(owner, id, 0, 1).is_err());
            assert!(backend.is_healthy());
            Ok(backend)
        },
    )
    .join()
    .map_err(|_| std::io::Error::other("CUDA worker panicked"))??;
    assert!(backend.is_healthy());
    let mut memory = MemoryManager::new(backend);
    println!("backend: {}", memory.query().name);
    let owner = TenantId(1);
    let foreign = TenantId(2);
    for elements in [1, 257, MAX_VECTOR_ELEMENTS] {
        let bytes = u64::from(elements) * 4;
        let a = memory.allocate(owner, bytes, 1024 * 1024)?;
        let b = memory.allocate(owner, bytes, 1024 * 1024)?;
        let c = memory.allocate(owner, bytes, 1024 * 1024)?;
        assert_eq!(memory.read(owner, c, 0, bytes)?, vec![0; bytes as usize]);
        let left: Vec<u8> = (0..elements)
            .flat_map(|i| i.wrapping_add(u32::MAX - 10).to_le_bytes())
            .collect();
        let right: Vec<u8> = (0..elements)
            .flat_map(|i| i.wrapping_mul(3).to_le_bytes())
            .collect();
        memory.write(owner, a, 0, &left)?;
        memory.write(owner, b, 0, &right)?;
        let job = VectorAdd {
            left: a,
            right: b,
            output: c,
            elements,
        };
        assert_eq!(
            memory.vector_add(foreign, job),
            Err(CogError::AllocationAccessDenied)
        );
        assert!(memory
            .vector_add(owner, VectorAdd { output: a, ..job })
            .is_err());
        assert!(memory
            .vector_add(owner, VectorAdd { elements: 0, ..job })
            .is_err());
        assert!(memory
            .vector_add(
                owner,
                VectorAdd {
                    elements: MAX_VECTOR_ELEMENTS + 1,
                    ..job
                }
            )
            .is_err());
        assert_eq!(memory.read(owner, c, 0, bytes)?, vec![0; bytes as usize]);
        let completion = memory.vector_add(owner, job)?;
        let actual = memory.read(owner, c, 0, bytes)?;
        for (index, word) in actual.chunks_exact(4).enumerate() {
            let i = index as u32;
            assert_eq!(
                u32::from_le_bytes(word.try_into()?),
                i.wrapping_add(u32::MAX - 10)
                    .wrapping_add(i.wrapping_mul(3))
            );
        }
        println!(
            "vector_add elements={elements} host_submit_and_sync_ns={}",
            completion.host_elapsed_ns
        );
        memory.free(owner, a)?;
        assert!(memory.read(owner, a, 0, 1).is_err());
        memory.free(owner, b)?;
        memory.free(owner, c)?;
        assert_eq!(memory.usage(owner), 0);
        // Readback confirms newly exposed bytes, not physical cache erasure or
        // that the driver reuses the same underlying device storage.
        let recycled = memory.allocate(foreign, bytes, 1024 * 1024)?;
        assert_eq!(
            memory.read(foreign, recycled, 0, bytes)?,
            vec![0; bytes as usize]
        );
        memory.free(foreign, recycled)?;
    }
    assert_eq!(memory.query().allocated_memory_bytes, 0);
    assert!(memory.cleanup_tenant(owner).failures.is_empty());
    assert!(memory.cleanup_tenant(foreign).failures.is_empty());
    println!("hardware smoke passed; managed allocations returned to zero");
    Ok(())
}
