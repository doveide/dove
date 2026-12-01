import pytest

from cart import total


def test_adds():
    assert 1 + 2 == 3


def test_total():
    print("computing total")
    assert total() == 10000


class TestDiscounts:
    @pytest.mark.parametrize("percent,left", [(10, 90), (50, 50)])
    def test_percent(self, percent, left):
        assert 100 - percent == left

    async def test_async(self):
        pass


@pytest.mark.skip(reason="not ready")
def test_later():
    pass


class TestRefunds:
    def test_percent(self):
        pass
