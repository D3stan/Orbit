# Why can “On disk” be larger than “Size”?

**Size** is the file’s logical length. **On disk** is the allocation reported by the filesystem. Windows can allocate space in whole clusters and reserve space beyond the end of a file. Sparse or compressed files can use less space than their length suggests.

For example, **42 GiB Size** and **56 GiB On disk** for `pagefile.sys` are consistent with 14 GiB of extra allocation. Rounding to a whole cluster alone cannot explain that gap. Both readers preserve these values in synthetic tests. The figures alone can’t establish whether the saved metadata is current, how much paging space Windows is using, or how much space could be reclaimed.

## What each scan reads

- [Standard](../crates/orbit-core/src/folder/batch.rs) takes `EndOfFile` and `AllocationSize` from the same Windows directory entry. It uses the reported allocation for sparse and compressed files too, without opening each file to verify its physical layout.
- [Fast](../crates/orbit-ntfs/src/mft/record.rs) reads the unnamed data stream in the NTFS master file table. The first extent gives the totals for the whole stream, including any preallocation. Sparse and compressed streams have a separate physical allocation field. A small file stored entirely inside its file record shows zero additional bytes on disk. Fast excludes named streams.

Orbit shows the last saved scan. Directory metadata can lag changes, and neither scan freezes the drive. Fast rereads records identified by the change journal; an incremental refresh can retain earlier values for other files. Check the scan time and any **local estimate** label when comparing values. A failed or cancelled refresh can leave the previous result in view.
