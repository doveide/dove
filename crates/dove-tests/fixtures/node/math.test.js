const { test, describe, it } = require('node:test');
const assert = require('node:assert');

test('adds numbers', () => {
  assert.strictEqual(1 + 2, 3);
});

test('totals the cart', () => {
  console.log('computing total');
  assert.strictEqual(9976, 10000);
});

test('skipped one', { skip: 'not ready' }, () => {});

test('todo one', { todo: true }, () => {});

describe('orders', () => {
  it('creates an order', () => {
    assert.ok(true);
  });
  describe('refunds', () => {
    it('refunds in full', () => {
      assert.deepStrictEqual({ a: 1 }, { a: 2 });
    });
  });
});

test('parent with subtests', async (t) => {
  await t.test('first child', () => {});
  await t.test('second child', () => {
    throw new Error('boom');
  });
});
