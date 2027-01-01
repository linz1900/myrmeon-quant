"""Stop the real HTTPS client at the first socket call. No DNS or network."""
import os
from pathlib import Path
import sys
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import workbench_bridge as bridge


class ProbeRoute(unittest.TestCase):
    def test_first_hop_matches_explicit_native_exchange_route(self):
        public = ("api.binance.com", 443)
        gateway = ("saved.invalid", 8888)
        saved = "http://saved.invalid:8888"
        other = {"HTTPS_PROXY": "http://wrong.invalid:8080", "MYRMEON_EXCHANGE_PROXY": "direct"}
        for setting, environment, expected, bypass in (
            (saved, {}, gateway, False),
            (saved, other, gateway, False),
            ("direct", other, public, False),
            (saved, dict(other, NO_PROXY=".binance.com"), gateway, False),
            (saved, dict(other, NO_PROXY="example.invalid"), gateway, False),
        ):
            if os.name == "nt":
                environment = dict(environment, SYSTEMROOT=os.environ["SYSTEMROOT"])
            with self.subTest(setting=setting, environment=environment), \
                    patch.dict(os.environ, environment, clear=True), \
                    patch.object(bridge, "read_user_settings", return_value=dict(exchange_proxy=setting)), \
                    patch("socket.create_connection", side_effect=ConnectionRefusedError) as connect:
                result = bridge.settings_probe({})
                connect.assert_called_once()
                self.assertEqual(connect.call_args.args[0], expected)
                self.assertEqual(result["route"], "direct" if expected == public else saved)
                self.assertEqual(result["bypassed"], bypass)
                self.assertFalse(result["reachable"])
                self.assertEqual(result["error"], "ConnectionRefusedError")
                self.assertEqual(dict(os.environ), environment)

    def test_bridge_children_use_the_selected_exchange_route(self):
        import io
        for saved, expected in [(None, "http://process.invalid:9999"), ("direct", "direct"),
                                ("http://saved.invalid:8888", "http://saved.invalid:8888")]:
            with patch.dict(os.environ, MYRMEON_EXCHANGE_PROXY="http://process.invalid:9999"), \
                    patch.object(bridge, "read_user_settings", return_value={"exchange_proxy": saved}), \
                    patch.object(sys, "stdin", io.StringIO("")), patch.object(sys, "stdout", io.StringIO()), \
                    patch.object(bridge, "_control_bin", return_value=__file__), patch("subprocess.run") as run:
                bridge.main()
                run.return_value.returncode = 0
                run.return_value.stdout = '{"account_id":"a","identity_comparison":"UNOBSERVED","last_error":"ACCOUNT_NETWORK_UNAVAILABLE"}'
                self.assertEqual(bridge.accounts_refresh({"account":"a"})["error"], "ACCOUNT_NETWORK_UNAVAILABLE")
                self.assertEqual(run.call_args.kwargs["env"]["MYRMEON_EXCHANGE_PROXY"], expected)

    def test_invalid_saved_route_never_falls_back_to_direct(self):
        for value in ("http://bad.invalid:0", "http://bad.invalid:65536", "bad"):
            with patch.object(bridge, "effective_proxy", return_value=(value, "desktop")), \
                    patch("socket.create_connection") as connect:
                self.assertEqual(bridge.settings_probe({})["error"], "PROXY_INVALID")
                connect.assert_not_called()

    def test_source_and_finish_time_apply_to_success_and_failure(self):
        with patch.object(bridge, "effective_proxy", return_value=("direct", "desktop")), \
                patch("http.client.HTTPSConnection") as client, \
                patch("time.time_ns", side_effect=[12_345_678, 45_678_912]):
            connection = client.return_value
            response = connection.getresponse.return_value.__enter__.return_value
            response.status = 200
            response.read.return_value = b'{"symbol":"BTCUSDT","bidPrice":"1","askPrice":"2"}'
            success = bridge.settings_probe({"symbol": "IGNORED"})
            self.assertTrue(success["reachable"])
            client.assert_called_once_with("api.binance.com", timeout=8)
            connection.request.assert_called_once_with("GET", "/api/v3/ticker/bookTicker?symbol=BTCUSDT",
                                                       headers={"User-Agent": "myrmeon-desktop"})
            response.read.return_value = b'{"symbol":"BTCUSDT","bidPrice":true,"askPrice":"0.00"}'
            failed = bridge.settings_probe({})
            self.assertFalse(failed["reachable"])
            self.assertEqual(failed["error"], "INVALID_BOOK_TICKER")
            for result, at in [(success, 12), (failed, 45)]:
                self.assertEqual((result["source"], result["product"], result["symbol"], result["checked_at_ms"]),
                                 ("api.binance.com", "SPOT", "BTCUSDT", at))

    def test_proxy_tunnels_to_the_public_host_and_does_not_follow_redirects(self):
        with patch.object(bridge, "effective_proxy", return_value=("http://saved.invalid:8888", "desktop")), \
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
