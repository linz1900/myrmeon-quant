"""Stop the real HTTPS client at the first socket call. No DNS or network."""
import os
from pathlib import Path
import sys
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import workbench_bridge as bridge


class ProbeRoute(unittest.TestCase):
    def test_first_hop_uses_saved_route_unless_explicitly_excluded(self):
        public = ("api.binance.com", 443)
        gateway = ("saved.invalid", 8888)
        saved = "http://saved.invalid:8888"
        other = {"HTTPS_PROXY": "http://wrong.invalid:8080", "MYRMEON_EXCHANGE_PROXY": "direct"}
        for setting, environment, expected, bypass in (
            (saved, {}, gateway, False),
            (saved, other, gateway, False),
            ("direct", other, public, False),
            (saved, dict(other, NO_PROXY=".binance.com"), public, True),
            (saved, dict(other, NO_PROXY="example.invalid"), gateway, False),
        ):
            with self.subTest(setting=setting, environment=environment), \
                    patch.dict(os.environ, environment, clear=True), \
                    patch.object(bridge, "read_user_settings", return_value=dict(exchange_proxy=setting)), \
                    patch("urllib.request.proxy_bypass", side_effect=self.env_bypass), \
                    patch("socket.create_connection", side_effect=ConnectionRefusedError) as connect:
                result = bridge.settings_probe({})
                connect.assert_called_once()
                self.assertEqual(connect.call_args.args[0], expected)
                self.assertEqual(result["route"], "direct" if expected == public else saved)
                self.assertEqual(result["bypassed"], bypass)
                self.assertFalse(result["reachable"])
                self.assertEqual(result["error"], "ConnectionRefusedError")
                self.assertEqual(dict(os.environ), environment)

    @staticmethod
    def env_bypass(host):
        # Isolate the exception list from host OS registry / system preferences.
        from urllib.request import proxy_bypass_environment
        return proxy_bypass_environment(host)

    def test_invalid_saved_route_never_falls_back_to_direct(self):
        for value in ("http://bad.invalid:0", "http://bad.invalid:65536", "bad"):
            with patch.object(bridge, "effective_proxy", return_value=(value, "desktop")), \
                    patch("socket.create_connection") as connect:
                self.assertEqual(bridge.settings_probe({})["error"], "PROXY_INVALID")
                connect.assert_not_called()

    def test_proxy_tunnels_to_the_public_host_and_does_not_follow_redirects(self):
        with patch.object(bridge, "effective_proxy", return_value=("http://saved.invalid:8888", "desktop")), \
                patch("urllib.request.proxy_bypass", return_value=False), \
                patch("http.client.HTTPSConnection") as client:
            connection = client.return_value
            response = connection.getresponse.return_value.__enter__.return_value
            response.status = 302
            self.assertFalse(bridge.settings_probe({})["reachable"])
            connection.set_tunnel.assert_called_once_with("api.binance.com", 443)
            connection.request.assert_called_once()
            connection.close.assert_called_once()
            response.status = 200
            response.read.return_value = b'{"symbol":"BTCUSDT","bidPrice":"1","askPrice":"2"}'
            self.assertTrue(bridge.settings_probe({})["reachable"])
