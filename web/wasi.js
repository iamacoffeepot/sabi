// Zero-dependency in-memory WASI preview1 shim implementing the exact 27 calls
// used by analyse.wasm, emit.wasm, and link.wasm over (/in, /store, /out).

const ERRNO = {
  SUCCESS: 0,
  ACCES: 2,
  BADF: 8,
  EXIST: 20,
  INVAL: 28,
  ISDIR: 31,
  NOENT: 44,
  NOSYS: 52,
  NOTDIR: 54,
  NOTEMPTY: 55,
  ROFS: 69,
};

const FILETYPE = {
  UNKNOWN: 0,
  CHARACTER_DEVICE: 2,
  DIRECTORY: 3,
  REGULAR_FILE: 4,
};

const OFLAGS = {
  CREAT: 1,
  DIRECTORY: 2,
  EXCL: 4,
  TRUNC: 8,
};

const FDFLAGS = {
  APPEND: 1,
};

const ALL_RIGHTS = 0x1fffffffn;
const encoder = new TextEncoder();
const decoder = new TextDecoder();

export class WasiExit extends Error {
  constructor(code) {
    super(`WASI proc_exit(${code})`);
    this.code = code;
  }
}

class MemFile {
  constructor(bytes, writable = false, ino = 1) {
    this.kind = 'file';
    this.bytes = bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes);
    this.writable = writable;
    this.ino = ino;
  }
}

class MemDir {
  constructor(writable = false, ino = 1) {
    this.kind = 'dir';
    this.entries = new Map();
    this.writable = writable;
    this.ino = ino;
  }
}

export class WasiInstance {
  constructor({ inputBytes, storeMap, args = ['program'], env = [] }) {
    this.storeMap = storeMap;
    this.args = args.map((s) => encoder.encode(s));
    this.env = env.map((s) => encoder.encode(s));
    this.stdoutChunks = [];
    this.stderrChunks = [];
    this.nextIno = 10;
    this.memory = null;

    // Virtual filesystem: / (ro), /in/input (ro), /store (virtual backed by storeMap), /out + /out/staged (rw)
    this.root = new MemDir(false, 1);
    const inDir = new MemDir(false, 2);
    inDir.entries.set('input', new MemFile(inputBytes, false, 3));
    this.root.entries.set('in', inDir);

    this.storeDir = { kind: 'store_root', writable: false, ino: 4 };
    this.root.entries.set('store', this.storeDir);

    this.outDir = new MemDir(true, 5);
    this.stagedDir = new MemDir(true, 6);
    this.outDir.entries.set('staged', this.stagedDir);
    this.root.entries.set('out', this.outDir);

    // File descriptors: 0=stdin, 1=stdout, 2=stderr, 3=preopen "/"
    this.fds = new Map();
    this.fds.set(0, { kind: 'stdio', stream: 'stdin' });
    this.fds.set(1, { kind: 'stdio', stream: 'stdout' });
    this.fds.set(2, { kind: 'stdio', stream: 'stderr' });
    this.fds.set(3, { kind: 'dir', node: this.root, path: '/', preopen: true });
    this.nextFd = 4;

    // Deterministic PRNG state (xorshift64*)
    this.rngState = 0x9e3779b97f4a7c15n;
  }

  attachMemory(memory) {
    this.memory = memory;
  }

  getStdout() {
    return concatChunks(this.stdoutChunks);
  }

  getStderr() {
    return concatChunks(this.stderrChunks);
  }

  getResultBytes() {
    const node = this.outDir.entries.get('result');
    return node && node.kind === 'file' ? node.bytes : null;
  }

  getStagedEntries() {
    const out = [];
    for (const [name, node] of this.stagedDir.entries.entries()) {
      if (node.kind === 'file') {
        out.push([name, node.bytes]);
      }
    }
    return out;
  }

  view() {
    return new DataView(this.memory.buffer);
  }

  u8() {
    return new Uint8Array(this.memory.buffer);
  }

  readStr(ptr, len) {
    return decoder.decode(this.u8().subarray(ptr, ptr + len));
  }

  allocFd(entry) {
    while (this.fds.has(this.nextFd)) {
      this.nextFd += 1;
    }
    const fd = this.nextFd;
    this.fds.set(fd, entry);
    this.nextFd += 1;
    return fd;
  }

  normalizePath(basePath, relPath) {
    const combined = relPath.startsWith('/') ? relPath : `${basePath}/${relPath}`;
    const parts = [];
    for (const seg of combined.split('/')) {
      if (!seg || seg === '.') continue;
      if (seg === '..') {
        if (parts.length === 0) return null;
        parts.pop();
      } else {
        parts.push(seg);
      }
    }
    return parts;
  }

  resolveParts(parts) {
    if (parts.length === 0) return { node: this.root, parent: null, name: '' };
    let cur = this.root;
    let parent = null;
    let name = '';

    for (let i = 0; i < parts.length; i++) {
      const seg = parts[i];
      parent = cur;
      name = seg;

      if (cur.kind === 'store_root') {
        if (seg.length === 2 && /^[0-9a-f]{2}$/.test(seg)) {
          cur = { kind: 'store_shard', prefix: seg, writable: false, ino: 0x10000 + parseInt(seg, 16) };
          continue;
        }
        return { node: null, parent, name, missingAt: i };
      }
      if (cur.kind === 'store_shard') {
        if (seg.length === 64 && seg.startsWith(cur.prefix)) {
          const data = this.storeMap.get(seg);
          if (data) {
            cur = new MemFile(data, false, 0x20000 + (parseInt(seg.slice(0, 8), 16) >>> 0));
            continue;
          }
        }
        return { node: null, parent, name, missingAt: i };
      }
      if (cur.kind !== 'dir') {
        return { node: null, parent: null, name: seg, notDir: true };
      }
      const next = cur.entries.get(seg);
      if (!next) {
        return { node: null, parent: cur, name: seg, missingAt: i };
      }
      cur = next;
    }
    return { node: cur, parent, name };
  }

  writeFilestat(bufPtr, node) {
    const dv = this.view();
    dv.setBigUint64(bufPtr + 0, 1n, true); // dev
    dv.setBigUint64(bufPtr + 8, BigInt(node.ino || 1), true); // ino
    const ft = node.kind === 'file' ? FILETYPE.REGULAR_FILE : FILETYPE.DIRECTORY;
    dv.setUint8(bufPtr + 16, ft);
    dv.setBigUint64(bufPtr + 24, 1n, true); // nlink
    const size = node.kind === 'file' ? BigInt(node.bytes.length) : 0n;
    dv.setBigUint64(bufPtr + 32, size, true); // size
    dv.setBigUint64(bufPtr + 40, 0n, true); // atim
    dv.setBigUint64(bufPtr + 48, 0n, true); // mtim
    dv.setBigUint64(bufPtr + 56, 0n, true); // ctim
  }

  listDirEntries(node) {
    if (node.kind === 'dir') {
      const list = [];
      for (const [name, child] of node.entries.entries()) {
        list.push([name, child.ino || 1, child.kind === 'file' ? FILETYPE.REGULAR_FILE : FILETYPE.DIRECTORY]);
      }
      list.sort((a, b) => (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0));
      return list;
    }
    if (node.kind === 'store_root') {
      const shards = new Set();
      for (const hex of this.storeMap.keys()) {
        shards.add(hex.slice(0, 2));
      }
      return Array.from(shards)
        .sort()
        .map((s) => [s, 0x10000 + parseInt(s, 16), FILETYPE.DIRECTORY]);
    }
    if (node.kind === 'store_shard') {
      const items = [];
      for (const hex of this.storeMap.keys()) {
        if (hex.startsWith(node.prefix)) {
          items.push([hex, 0x20000 + (parseInt(hex.slice(0, 8), 16) >>> 0), FILETYPE.REGULAR_FILE]);
        }
      }
      items.sort((a, b) => (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0));
      return items;
    }
    return [];
  }

  imports() {
    const self = this;
    return {
      wasi_snapshot_preview1: {
        args_sizes_get(argcPtr, argvBufSizePtr) {
          const dv = self.view();
          dv.setUint32(argcPtr, self.args.length, true);
          let total = 0;
          for (const a of self.args) total += a.length + 1;
          dv.setUint32(argvBufSizePtr, total, true);
          return ERRNO.SUCCESS;
        },

        args_get(argvPtr, argvBufPtr) {
          const dv = self.view();
          const mem = self.u8();
          let bufOff = argvBufPtr;
          for (let i = 0; i < self.args.length; i++) {
            dv.setUint32(argvPtr + i * 4, bufOff, true);
            mem.set(self.args[i], bufOff);
            mem[bufOff + self.args[i].length] = 0;
            bufOff += self.args[i].length + 1;
          }
          return ERRNO.SUCCESS;
        },

        environ_sizes_get(countPtr, bufSizePtr) {
          const dv = self.view();
          dv.setUint32(countPtr, self.env.length, true);
          let total = 0;
          for (const e of self.env) total += e.length + 1;
          dv.setUint32(bufSizePtr, total, true);
          return ERRNO.SUCCESS;
        },

        environ_get(envPtr, envBufPtr) {
          const dv = self.view();
          const mem = self.u8();
          let bufOff = envBufPtr;
          for (let i = 0; i < self.env.length; i++) {
            dv.setUint32(envPtr + i * 4, bufOff, true);
            mem.set(self.env[i], bufOff);
            mem[bufOff + self.env[i].length] = 0;
            bufOff += self.env[i].length + 1;
          }
          return ERRNO.SUCCESS;
        },

        clock_time_get(_id, _precision, timePtr) {
          // Fixed deterministic clock matching wasm-rustc-wasi.
          self.view().setBigUint64(timePtr, 1_700_000_000_000_000_000n, true);
          return ERRNO.SUCCESS;
        },

        random_get(bufPtr, bufLen) {
          const mem = self.u8();
          for (let i = 0; i < bufLen; i++) {
            let x = self.rngState;
            x ^= x >> 12n;
            x ^= (x << 25n) & 0xffffffffffffffffn;
            x ^= x >> 27n;
            self.rngState = x;
            mem[bufPtr + i] = Number((x * 0x2545f4914f6cdd1dn) & 0xffn);
          }
          return ERRNO.SUCCESS;
        },

        sched_yield() {
          return ERRNO.SUCCESS;
        },

        proc_exit(code) {
          throw new WasiExit(code >>> 0);
        },

        fd_prestat_get(fd, bufPtr) {
          const entry = self.fds.get(fd);
          if (!entry || !entry.preopen) return ERRNO.BADF;
          const dv = self.view();
          dv.setUint8(bufPtr, 0); // PREOPENTYPE_DIR
          dv.setUint32(bufPtr + 4, encoder.encode(entry.path).length, true);
          return ERRNO.SUCCESS;
        },

        fd_prestat_dir_name(fd, pathPtr, pathLen) {
          const entry = self.fds.get(fd);
          if (!entry || !entry.preopen) return ERRNO.BADF;
          const bytes = encoder.encode(entry.path);
          if (bytes.length > pathLen) return ERRNO.INVAL;
          self.u8().set(bytes, pathPtr);
          return ERRNO.SUCCESS;
        },

        fd_fdstat_get(fd, bufPtr) {
          const entry = self.fds.get(fd);
          if (!entry) return ERRNO.BADF;
          const dv = self.view();
          let ft = FILETYPE.REGULAR_FILE;
          if (entry.kind === 'stdio') ft = FILETYPE.CHARACTER_DEVICE;
          else if (entry.kind === 'dir') ft = FILETYPE.DIRECTORY;
          dv.setUint8(bufPtr + 0, ft);
          dv.setUint16(bufPtr + 2, entry.fdflags || 0, true);
          dv.setBigUint64(bufPtr + 8, ALL_RIGHTS, true);
          dv.setBigUint64(bufPtr + 16, ALL_RIGHTS, true);
          return ERRNO.SUCCESS;
        },

        fd_fdstat_set_flags(fd, flags) {
          const entry = self.fds.get(fd);
          if (!entry) return ERRNO.BADF;
          entry.fdflags = flags;
          return ERRNO.SUCCESS;
        },

        fd_filestat_get(fd, bufPtr) {
          const entry = self.fds.get(fd);
          if (!entry) return ERRNO.BADF;
          if (entry.kind === 'stdio') {
            self.writeFilestat(bufPtr, { kind: 'file', ino: fd, bytes: new Uint8Array(0) });
            self.view().setUint8(bufPtr + 16, FILETYPE.CHARACTER_DEVICE);
            return ERRNO.SUCCESS;
          }
          self.writeFilestat(bufPtr, entry.node);
          return ERRNO.SUCCESS;
        },

        fd_read(fd, iovsPtr, iovsLen, nreadPtr) {
          const entry = self.fds.get(fd);
          if (!entry) return ERRNO.BADF;
          const dv = self.view();
          if (entry.kind === 'stdio') {
            dv.setUint32(nreadPtr, 0, true);
            return ERRNO.SUCCESS;
          }
          if (entry.kind !== 'file') return ERRNO.ISDIR;
          const mem = self.u8();
          let total = 0;
          for (let i = 0; i < iovsLen; i++) {
            const ptr = dv.getUint32(iovsPtr + i * 8, true);
            const len = dv.getUint32(iovsPtr + i * 8 + 4, true);
            const avail = Math.max(0, entry.node.bytes.length - entry.offset);
            const count = Math.min(len, avail);
            if (count > 0) {
              mem.set(entry.node.bytes.subarray(entry.offset, entry.offset + count), ptr);
              entry.offset += count;
              total += count;
            }
            if (count < len) break;
          }
          dv.setUint32(nreadPtr, total, true);
          return ERRNO.SUCCESS;
        },

        fd_write(fd, iovsPtr, iovsLen, nwrittenPtr) {
          const entry = self.fds.get(fd);
          if (!entry) return ERRNO.BADF;
          const dv = self.view();
          const mem = self.u8();

          if (entry.kind === 'stdio') {
            let total = 0;
            for (let i = 0; i < iovsLen; i++) {
              const ptr = dv.getUint32(iovsPtr + i * 8, true);
              const len = dv.getUint32(iovsPtr + i * 8 + 4, true);
              if (len > 0) {
                const copy = mem.slice(ptr, ptr + len);
                if (entry.stream === 'stdout') self.stdoutChunks.push(copy);
                else if (entry.stream === 'stderr') self.stderrChunks.push(copy);
                total += len;
              }
            }
            dv.setUint32(nwrittenPtr, total, true);
            return ERRNO.SUCCESS;
          }

          if (entry.kind !== 'file') return ERRNO.ISDIR;
          if (!entry.node.writable) return ERRNO.ROFS;

          let total = 0;
          const chunks = [];
          for (let i = 0; i < iovsLen; i++) {
            const ptr = dv.getUint32(iovsPtr + i * 8, true);
            const len = dv.getUint32(iovsPtr + i * 8 + 4, true);
            if (len > 0) {
              chunks.push(mem.subarray(ptr, ptr + len));
              total += len;
            }
          }
          if (entry.fdflags & FDFLAGS.APPEND) {
            entry.offset = entry.node.bytes.length;
          }
          const needed = entry.offset + total;
          if (needed > entry.node.bytes.length) {
            // Grow capacity amortized or exact: keep exact logical length via separate view
            const next = new Uint8Array(needed);
            next.set(entry.node.bytes);
            entry.node.bytes = next;
          }
          for (const chunk of chunks) {
            entry.node.bytes.set(chunk, entry.offset);
            entry.offset += chunk.length;
          }
          dv.setUint32(nwrittenPtr, total, true);
          return ERRNO.SUCCESS;
        },

        fd_seek(fd, offsetBig, whence, newOffsetPtr) {
          const entry = self.fds.get(fd);
          if (!entry || entry.kind !== 'file') return ERRNO.BADF;
          const delta = Number(offsetBig);
          let next;
          if (whence === 0) next = delta;
          else if (whence === 1) next = entry.offset + delta;
          else if (whence === 2) next = entry.node.bytes.length + delta;
          else return ERRNO.INVAL;
          if (next < 0) return ERRNO.INVAL;
          entry.offset = next;
          self.view().setBigUint64(newOffsetPtr, BigInt(next), true);
          return ERRNO.SUCCESS;
        },

        fd_readdir(fd, bufPtr, bufLen, cookieBig, bufusedPtr) {
          const entry = self.fds.get(fd);
          if (!entry || entry.kind !== 'dir') return ERRNO.BADF;
          const items = self.listDirEntries(entry.node);
          const dv = self.view();
          const mem = self.u8();
          let used = 0;
          const startIndex = Number(cookieBig);
          for (let i = startIndex; i < items.length; i++) {
            const [name, ino, ft] = items[i];
            const nameBytes = encoder.encode(name);
            const recLen = 24 + nameBytes.length;
            const header = new Uint8Array(recLen);
            const hdv = new DataView(header.buffer);
            hdv.setBigUint64(0, BigInt(i + 1), true); // d_next
            hdv.setBigUint64(8, BigInt(ino), true); // d_ino
            hdv.setUint32(16, nameBytes.length, true); // d_namlen
            hdv.setUint8(20, ft); // d_type
            header.set(nameBytes, 24);
            const toCopy = Math.min(recLen, bufLen - used);
            mem.set(header.subarray(0, toCopy), bufPtr + used);
            used += toCopy;
            if (used >= bufLen) break;
          }
          dv.setUint32(bufusedPtr, used, true);
          return ERRNO.SUCCESS;
        },

        fd_renumber(from, to) {
          const entry = self.fds.get(from);
          if (!entry) return ERRNO.BADF;
          self.fds.set(to, entry);
          self.fds.delete(from);
          return ERRNO.SUCCESS;
        },

        fd_close(fd) {
          if (!self.fds.has(fd)) return ERRNO.BADF;
          self.fds.delete(fd);
          return ERRNO.SUCCESS;
        },

        path_open(dirfd, _dirflags, pathPtr, pathLen, oflags, _rightsBase, _rightsInheriting, fdflags, openedFdPtr) {
          const dir = self.fds.get(dirfd);
          if (!dir || dir.kind !== 'dir') return ERRNO.BADF;
          const rel = self.readStr(pathPtr, pathLen);
          const parts = self.normalizePath(dir.path, rel);
          if (parts === null) return ERRNO.ACCES;

          const resolved = self.resolveParts(parts);
          if (resolved.notDir) return ERRNO.NOTDIR;

          let node = resolved.node;
          if (!node) {
            if ((oflags & OFLAGS.CREAT) === 0) return ERRNO.NOENT;
            if (resolved.missingAt !== parts.length - 1 || !resolved.parent) return ERRNO.NOENT;
            if (!resolved.parent.writable) return ERRNO.ROFS;
            node = new MemFile(new Uint8Array(0), true, self.nextIno++);
            resolved.parent.entries.set(resolved.name, node);
          } else {
            if ((oflags & OFLAGS.CREAT) && (oflags & OFLAGS.EXCL)) return ERRNO.EXIST;
            if ((oflags & OFLAGS.DIRECTORY) && node.kind === 'file') return ERRNO.NOTDIR;
            if (oflags & OFLAGS.TRUNC) {
              if (node.kind !== 'file') return ERRNO.ISDIR;
              if (!node.writable) return ERRNO.ROFS;
              node.bytes = new Uint8Array(0);
            }
          }

          const fullPath = '/' + parts.join('/');
          const fdEntry =
            node.kind === 'file'
              ? { kind: 'file', node, offset: fdflags & FDFLAGS.APPEND ? node.bytes.length : 0, fdflags }
              : { kind: 'dir', node, path: fullPath, preopen: false, fdflags };
          const newFd = self.allocFd(fdEntry);
          self.view().setUint32(openedFdPtr, newFd, true);
          return ERRNO.SUCCESS;
        },

        path_filestat_get(dirfd, _flags, pathPtr, pathLen, bufPtr) {
          const dir = self.fds.get(dirfd);
          if (!dir || dir.kind !== 'dir') return ERRNO.BADF;
          const rel = self.readStr(pathPtr, pathLen);
          const parts = self.normalizePath(dir.path, rel);
          if (parts === null) return ERRNO.ACCES;
          const resolved = self.resolveParts(parts);
          if (resolved.notDir) return ERRNO.NOTDIR;
          if (!resolved.node) return ERRNO.NOENT;
          self.writeFilestat(bufPtr, resolved.node);
          return ERRNO.SUCCESS;
        },

        path_create_directory(dirfd, pathPtr, pathLen) {
          const dir = self.fds.get(dirfd);
          if (!dir || dir.kind !== 'dir') return ERRNO.BADF;
          const rel = self.readStr(pathPtr, pathLen);
          const parts = self.normalizePath(dir.path, rel);
          if (!parts || parts.length === 0) return ERRNO.EXIST;
          const resolved = self.resolveParts(parts);
          if (resolved.node) return ERRNO.EXIST;
          if (resolved.missingAt !== parts.length - 1 || !resolved.parent) return ERRNO.NOENT;
          if (!resolved.parent.writable) return ERRNO.ROFS;
          resolved.parent.entries.set(resolved.name, new MemDir(true, self.nextIno++));
          return ERRNO.SUCCESS;
        },

        path_remove_directory(dirfd, pathPtr, pathLen) {
          const dir = self.fds.get(dirfd);
          if (!dir || dir.kind !== 'dir') return ERRNO.BADF;
          const rel = self.readStr(pathPtr, pathLen);
          const parts = self.normalizePath(dir.path, rel);
          if (!parts || parts.length === 0) return ERRNO.ACCES;
          const resolved = self.resolveParts(parts);
          if (!resolved.node) return ERRNO.NOENT;
          if (resolved.node.kind !== 'dir') return ERRNO.NOTDIR;
          if (!resolved.parent || !resolved.parent.writable) return ERRNO.ROFS;
          if (resolved.node.entries.size > 0) return ERRNO.NOTEMPTY;
          resolved.parent.entries.delete(resolved.name);
          return ERRNO.SUCCESS;
        },

        path_unlink_file(dirfd, pathPtr, pathLen) {
          const dir = self.fds.get(dirfd);
          if (!dir || dir.kind !== 'dir') return ERRNO.BADF;
          const rel = self.readStr(pathPtr, pathLen);
          const parts = self.normalizePath(dir.path, rel);
          if (!parts || parts.length === 0) return ERRNO.ACCES;
          const resolved = self.resolveParts(parts);
          if (!resolved.node) return ERRNO.NOENT;
          if (resolved.node.kind !== 'file') return ERRNO.ISDIR;
          if (!resolved.parent || !resolved.parent.writable) return ERRNO.ROFS;
          resolved.parent.entries.delete(resolved.name);
          return ERRNO.SUCCESS;
        },

        path_rename(oldFd, oldPtr, oldLen, newFd, newPtr, newLen) {
          const od = self.fds.get(oldFd);
          const nd = self.fds.get(newFd);
          if (!od || od.kind !== 'dir' || !nd || nd.kind !== 'dir') return ERRNO.BADF;
          const oldParts = self.normalizePath(od.path, self.readStr(oldPtr, oldLen));
          const newParts = self.normalizePath(nd.path, self.readStr(newPtr, newLen));
          if (!oldParts || !newParts || oldParts.length === 0 || newParts.length === 0) return ERRNO.ACCES;
          const src = self.resolveParts(oldParts);
          if (!src.node) return ERRNO.NOENT;
          if (!src.parent || !src.parent.writable) return ERRNO.ROFS;
          const dst = self.resolveParts(newParts);
          if (!dst.parent || (!dst.node && dst.missingAt !== newParts.length - 1)) return ERRNO.NOENT;
          if (!dst.parent.writable) return ERRNO.ROFS;
          dst.parent.entries.set(dst.name, src.node);
          src.parent.entries.delete(src.name);
          return ERRNO.SUCCESS;
        },

        path_link(oldFd, _oldFlags, oldPtr, oldLen, newFd, newPtr, newLen) {
          const od = self.fds.get(oldFd);
          const nd = self.fds.get(newFd);
          if (!od || od.kind !== 'dir' || !nd || nd.kind !== 'dir') return ERRNO.BADF;
          const oldParts = self.normalizePath(od.path, self.readStr(oldPtr, oldLen));
          const newParts = self.normalizePath(nd.path, self.readStr(newPtr, newLen));
          if (!oldParts || !newParts || oldParts.length === 0 || newParts.length === 0) return ERRNO.ACCES;
          const src = self.resolveParts(oldParts);
          if (!src.node) return ERRNO.NOENT;
          const dst = self.resolveParts(newParts);
          if (dst.node) return ERRNO.EXIST;
          if (!dst.parent || dst.missingAt !== newParts.length - 1) return ERRNO.NOENT;
          if (!dst.parent.writable) return ERRNO.ROFS;
          dst.parent.entries.set(dst.name, src.node);
          return ERRNO.SUCCESS;
        },

        path_readlink() {
          return ERRNO.INVAL;
        },
      },
    };
  }
}

function concatChunks(chunks) {
  let len = 0;
  for (const c of chunks) len += c.length;
  const out = new Uint8Array(len);
  let off = 0;
  for (const c of chunks) {
    out.set(c, off);
    off += c.length;
  }
  return out;
}
