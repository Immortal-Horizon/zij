/** Engine-free Zij Agent daemon protocol v1 framing helpers. */

import { Buffer } from "node:buffer";
import { Socket } from "node:net";

export const PROTOCOL = 1;
export const MAX_REQUEST_BYTES = 3 * 1024 * 1024;
export const MAX_RESPONSE_BYTES = 4 * 1024 * 1024;

export type Request = {
  protocol: number;
  operation: string;
  workspace?: string | null;
  mode?: string | null;
  limit?: number | null;
  session?: string | null;
  after?: string | null;
  data?: unknown;
  client_config?: unknown;
  client_configs?: unknown[];
};

export type Response = {
  protocol: number;
  status: string;
  version?: string;
  pid?: number;
  data?: unknown;
};

export class ProtocolError extends Error {
  readonly response?: Response;

  constructor(message: string, response?: Response) {
    super(message);
    this.name = "ProtocolError";
    this.response = response;
  }
}

export function encodeFrame(value: unknown, maxBytes = MAX_REQUEST_BYTES): Buffer {
  const body = Buffer.from(JSON.stringify(value), "utf8");
  if (body.length === 0 || body.length > maxBytes) {
    throw new ProtocolError(`frame body must be between 1 and ${maxBytes} bytes`);
  }
  const frame = Buffer.allocUnsafe(4 + body.length);
  frame.writeUInt32BE(body.length, 0);
  body.copy(frame, 4);
  return frame;
}

export async function readFrame(socket: Socket, maxBytes = MAX_RESPONSE_BYTES): Promise<unknown> {
  const header = await readExactly(socket, 4);
  const length = header.readUInt32BE(0);
  if (length === 0 || length > maxBytes) {
    throw new ProtocolError(`frame body must be between 1 and ${maxBytes} bytes`);
  }
  const body = await readExactly(socket, length);
  try {
    return JSON.parse(body.toString("utf8")) as unknown;
  } catch {
    throw new ProtocolError("daemon returned invalid JSON");
  }
}

export async function call(socket: Socket, request: Request): Promise<Response> {
  socket.write(encodeFrame(request));
  const value = await readFrame(socket);
  if (!value || typeof value !== "object" || Array.isArray(value)) {
    throw new ProtocolError("daemon returned a non-object response");
  }
  const response = value as Response;
  if (typeof response.status !== "string") {
    throw new ProtocolError("daemon response omitted status");
  }
  return response;
}

function readExactly(socket: Socket, size: number): Promise<Buffer> {
  return new Promise((resolve, reject) => {
    const chunks: Buffer[] = [];
    let received = 0;
    const cleanup = () => {
      socket.off("data", onData);
      socket.off("error", onError);
      socket.off("end", onEnd);
      socket.off("close", onClose);
    };
    const finish = (error?: Error) => {
      cleanup();
      if (error) reject(error);
      else resolve(Buffer.concat(chunks, received));
    };
    const onData = (chunk: Buffer) => {
      const remaining = size - received;
      const piece = chunk.subarray(0, remaining);
      chunks.push(piece);
      received += piece.length;
      if (received === size) finish();
      else if (chunk.length > remaining) {
        socket.unshift(chunk.subarray(remaining));
      }
    };
    const onError = (error: Error) => finish(error);
    const onEnd = () => finish(new Error("daemon closed the connection before sending a complete frame"));
    const onClose = () => {
      if (received !== size) onEnd();
    };
    socket.on("data", onData);
    socket.once("error", onError);
    socket.once("end", onEnd);
    socket.once("close", onClose);
  });
}
