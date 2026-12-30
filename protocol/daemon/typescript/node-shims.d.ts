// Minimal declarations keep the reference sources type-checkable without
// forcing a package manager or a generated SDK into the protocol directory.
// Applications should install @types/node for the complete Node API.
declare module "node:buffer" {
  class Buffer {
    static from(value: string, encoding?: string): Buffer;
    static allocUnsafe(size: number): Buffer;
    static concat(chunks: Buffer[], totalLength?: number): Buffer;
    readonly length: number;
    subarray(start?: number, end?: number): Buffer;
    copy(target: Buffer, targetStart?: number): number;
    writeUInt32BE(value: number, offset: number): number;
    readUInt32BE(offset: number): number;
    toString(encoding?: string): string;
  }
  export { Buffer };
}

declare module "node:net" {
  import { Buffer } from "node:buffer";
  class Socket {
    write(data: Buffer): boolean;
    end(): void;
    unshift(data: Buffer): void;
    on(event: "data", listener: (chunk: Buffer) => void): this;
    once(event: "error", listener: (error: Error) => void): this;
    once(event: "end", listener: () => void): this;
    once(event: "close", listener: () => void): this;
    off(event: "data", listener: (chunk: Buffer) => void): this;
    off(event: "error", listener: (error: Error) => void): this;
    off(event: "end", listener: () => void): this;
    off(event: "close", listener: () => void): this;
  }
  function connect(path: string): Socket;
  export { Socket, connect };
}
