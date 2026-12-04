import type { EngineCommand } from "./types";

export interface EngineTransport {
  start(onData: (chunk: Uint8Array) => void, onClose: () => void): Promise<void>;
  send(command: EngineCommand): Promise<void>;
  stop(): Promise<void>;
}

export type CredentialStatus = { hasSavedKey: boolean };

export interface SecureCredentialTransport extends EngineTransport {
  credentialStatus(): Promise<CredentialStatus>;
  stageOpenRouterKey(key: string): Promise<void>;
  commitOpenRouterKey(): Promise<CredentialStatus>;
  discardOpenRouterKeyCandidate(): Promise<void>;
  deleteOpenRouterKey(): Promise<void>;
}

export function supportsSecureCredentials(
  transport: EngineTransport,
): transport is SecureCredentialTransport {
  return "credentialStatus" in transport &&
    "stageOpenRouterKey" in transport &&
    "commitOpenRouterKey" in transport &&
    "discardOpenRouterKeyCandidate" in transport &&
    "deleteOpenRouterKey" in transport;
}

export type EngineEventListener = (event: import("./types").EngineEvent) => void;
