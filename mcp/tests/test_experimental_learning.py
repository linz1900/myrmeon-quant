"""Experimental labels must never alter the pinned registry entries."""
import json
from copy import deepcopy
from unittest import TestCase
from unittest.mock import Mock, patch

import myrmeon_mcp_server as server


class LearningDiscoveryTests(TestCase):
    def test_only_available_learners_are_experimental(self):
        for candle in (False, True):
            with self.subTest(candle=candle):
                keys = [("ema.standard", "1"), ("rolling", "1"),
                        ("online.direction_probability", "1")]
                if candle:
                    keys.extend([("online.candle", "1"), ("online.candle", "2"),
                                 ("feature.lag_return", "2")])
                entries = [dict(component_id=name, semantic_version=version,
                                descriptor_digest="test") for name, version in keys]
                original = deepcopy(entries)
                facade = Mock()
                facade.bridge.list_components.return_value = {
                    "catalog": {"components": entries},
                    "component_count": len(entries),
                    "registry_digest": "original-registry",
                    "catalog_digest": "original-catalog",
                }
                facade.product.interval.return_value = {}
                with patch.object(server, "_audit"):
                    result = server.ManagementFacade.tool_list_components(facade)
                facade._authorize.assert_called_once_with("list_components")
                self.assertEqual(entries, original)
                self.assertEqual(result.structured_content["components"], original)
                self.assertEqual(result.structured_content["catalog_digest"], "original-catalog")
                for view in (result.structured_content, json.loads(result.content[0].text)):
                    self.assertEqual(view["registry_digest"], "original-registry")
                    self.assertEqual(view["experimental_components"], [
                        dict(component_id=name, semantic_version=version,
                             feature="Online learning", status="Experimental")
                        for name, version in keys if name.startswith("online.")
                    ])
