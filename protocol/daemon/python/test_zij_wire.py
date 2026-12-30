import json
import socket
import struct
import threading
import unittest
from unittest import mock
from pathlib import Path

from zij_wire import ProtocolError, read_frame, request, write_frame
from zij_client import ZijDaemonClient

FIXTURES = Path(__file__).resolve().parents[1] / "fixtures" / "v1"


class WireContractTests(unittest.TestCase):
    def fixture(self, name):
        return json.loads((FIXTURES / name).read_text(encoding="utf-8"))

    def test_health_fixture_uses_versioned_envelope(self):
        request_fixture = self.fixture("health-request.json")
        response_fixture = self.fixture("health-response.json")
        self.assertEqual(request_fixture["protocol"], 1)
        self.assertEqual(request_fixture["operation"], "health")
        self.assertEqual(response_fixture["status"], "ok")

    def test_session_list_fixture_uses_stable_summary_fields(self):
        response = self.fixture("session-list-response.json")
        self.assertEqual(response["protocol"], 1)
        self.assertEqual(response["status"], "ok")
        session = response["data"][0]
        self.assertEqual(session["id"], "ses_123")
        self.assertEqual(session["permission_mode"], "ask")
        self.assertIn("agent_id", session)
        self.assertIn("model_ref", session)

    def test_client_writes_request_and_reads_response(self):
        client, server = socket.socketpair()
        response = self.fixture("health-response.json")

        def serve_once():
            request_body = bytearray()
            size = struct.unpack(">I", server.recv(4))[0]
            while len(request_body) < size:
                request_body.extend(server.recv(size - len(request_body)))
            received = json.loads(request_body)
            self.assertEqual(received["operation"], "health")
            write_frame(server, response)
            server.close()

        worker = threading.Thread(target=serve_once)
        worker.start()
        self.assertEqual(request(client, "health")["status"], "ok")
        client.close()
        worker.join()

    def test_incompatible_fixture_explains_supported_protocols(self):
        response = self.fixture("incompatible-response.json")
        client, server = socket.socketpair()

        def serve_once():
            read_frame(server, maximum=3 * 1024 * 1024)
            write_frame(server, response)
            server.close()

        worker = threading.Thread(target=serve_once)
        worker.start()
        with self.assertRaisesRegex(ProtocolError, r"supported versions: \[1\]"):
            request(client, "health")
        client.close()
        worker.join()

    def test_rejects_zero_and_oversized_frames_before_body_read(self):
        for size, maximum in [(0, 10), (11, 10)]:
            reader, writer = socket.socketpair()
            writer.sendall(struct.pack(">I", size))
            with self.assertRaises(ProtocolError):
                read_frame(reader, maximum=maximum)
            reader.close()
            writer.close()

    def test_python_client_rejects_non_success_status(self):
        if not hasattr(socket, "AF_UNIX"):
            self.skipTest("reference client uses Unix sockets")
        client, server = socket.socketpair()

        def serve_once():
            read_frame(server)
            write_frame(server, {"protocol": 1, "status": "error", "data": {"error": "no"}})
            server.close()

        worker = threading.Thread(target=serve_once)
        worker.start()
        reference = ZijDaemonClient("unused")
        with mock.patch.object(reference, "socket_path", "unused"):
            with mock.patch("zij_client.socket.socket", return_value=client):
                with self.assertRaisesRegex(ProtocolError, "no"):
                    reference.health()
        worker.join()


if __name__ == "__main__":
    unittest.main()
