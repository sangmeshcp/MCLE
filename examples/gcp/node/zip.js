// A minimal uncompressed zip writer, so the example needs no zip library.
import { crc32 } from "node:zlib";

const u16 = (v) => { const b = Buffer.alloc(2); b.writeUInt16LE(v); return b; };
const u32 = (v) => { const b = Buffer.alloc(4); b.writeUInt32LE(v >>> 0); return b; };

export function zip(files) {
  const entries = [];
  const directory = [];
  let offset = 0;
  for (const [name, text] of Object.entries(files)) {
    const data = Buffer.from(text);
    // version, flags, method (stored), time, date (1980-01-01), crc, sizes, name length, extra
    const common = Buffer.concat([u16(20), u16(0), u16(0), u16(0), u16(0x21), u32(crc32(data)),
      u32(data.length), u32(data.length), u16(name.length), u16(0)]);
    const entry = Buffer.concat([u32(0x04034b50), common, Buffer.from(name), data]);
    directory.push(Buffer.concat([u32(0x02014b50), u16(20), common, u16(0), u16(0), u16(0), u32(0),
      u32(offset), Buffer.from(name)]));
    entries.push(entry);
    offset += entry.length;
  }
  const central = Buffer.concat(directory);
  const end = Buffer.concat([u32(0x06054b50), u16(0), u16(0), u16(directory.length), u16(directory.length),
    u32(central.length), u32(offset), u16(0)]);
  return Buffer.concat([...entries, central, end]);
}
