/** Small engine-free TypeScript client for Zij Agent's local daemon protocol. */

import { connect } from "node:net";
import { call, PROTOCOL, ProtocolError, Request, Response } from "./zij_wire.js";

export type SessionSummary = Record<string, unknown>;

export class ZijDaemonClient {
  constructor(readonly endpoint: string) {}

  async call(operation: string, fields: Omit<Request, "protocol" | "operation"> = {}): Promise<Response> {
    const socket = connect(this.endpoint);
    try {
      const response = await call(socket, {
        protocol: PROTOCOL,
        operation,
        ...fields,
      });
      if (response.status !== "ok" && response.status !== "stale") {
        const data = response.data;
        const message = data && typeof data === "object" && !Array.isArray(data)
          ? (data as Record<string, unknown>).error
          : undefined;
        throw new ProtocolError(
          typeof message === "string" ? message : `daemon operation ${operation} failed`,
          response,
        );
      }
      return response;
    } finally {
      socket.end();
    }
  }

  async health(): Promise<Response> {
    return this.call("health");
  }

  async sessions(workspace: string, limit = 20): Promise<SessionSummary[]> {
    const response = await this.call("sessions.list", { workspace, limit });
    if (!Array.isArray(response.data)) {
      throw new ProtocolError("sessions.list returned a non-array data value", response);
    }
    return response.data.filter((item): item is SessionSummary =>
      Boolean(item) && typeof item === "object" && !Array.isArray(item),
    );
  }
}
