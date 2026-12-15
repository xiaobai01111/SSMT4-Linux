// 远程目录与下载共用来源键的线上格式，应用不维护站点列表。
import { validGameId } from '../frame.mjs'

const text = value => typeof value === 'string'
const number = value => Number.isSafeInteger(value) && value > 0
const optionalText = value => value === null || text(value)
const record = value => value != null && Object.getPrototypeOf(value) === Object.prototype

// 来源语义由 Rust 核对。窗口只接受可作为稳定键的文本。
export const stableKey = value => validGameId(value) && !['constructor', '__proto__', 'prototype'].includes(value)
export const grantField = value => value === undefined
  || (text(value) && Boolean(value.trim()) && Buffer.byteLength(value) <= 2048 && !/\p{Cc}/u.test(value))

// 精确限制属性，避免未来新增的私有字段未经审查就进入渲染器。
function fields(value, required, optional = []) {
  return record(value) && required.every(key => Object.hasOwn(value, key))
    && Object.keys(value).every(key => required.includes(key) || optional.includes(key))
}

// 按操作限定字段；额外的账号、路径、附件地址等不能随无关请求进入原生 stdin。
const requests = {
  sources: op => fields(op, ['kind']),
  catalog: op => fields(op, ['kind', 'provider', 'query', 'page']) && text(op.query) && number(op.page),
  details: op => fields(op, ['kind', 'provider', 'item']) && number(op.item),
  description: op => fields(op, ['kind', 'provider', 'item']) && number(op.item),
  'save-credential': op => fields(op, ['kind', 'provider', 'token']) && text(op.token),
  'clear-credential': op => fields(op, ['kind', 'provider']),
}

export function acceptsRemote(body) {
  const op = body.operation
  return fields(body, ['game', 'operation']) && record(op) && text(op.kind) && Object.hasOwn(requests, op.kind)
    && requests[op.kind](op) && (op.kind === 'sources' || stableKey(op.provider))
}

function image(value) {
  return fields(value, ['thumbnail'], ['preview']) && text(value.thumbnail) && (value.preview === undefined || text(value.preview))
}

function account(value) {
  return value === null || (fields(value, ['configured', 'url']) && typeof value.configured === 'boolean' && text(value.url))
}

// 来源描述仅声明能力。不可在 Electron 里按标识推导账号和许可方案。
function provider(value) {
  return fields(value, ['id', 'name', 'account', 'grantScheme'])
    && stableKey(value.id) && text(value.name) && account(value.account) && optionalText(value.grantScheme)
}

function item(value) {
  return fields(value, ['id', 'name', 'author', 'category', 'url'], ['image'])
    && number(value.id) && text(value.name) && optionalText(value.author) && optionalText(value.category) && text(value.url)
    && (value.image === undefined || image(value.image))
}

// URL 只属于响应中的导航字段；提交附件时仅传稳定编号。
function file(value) {
  return fields(value, ['id', 'name', 'size'], ['url']) && number(value.id) && text(value.name)
    && Number.isSafeInteger(value.size) && value.size >= 0 && (value.url === undefined || text(value.url))
}

// 只移交公开回执字段。令牌、授权及配置内部字段不属于前端契约。
const replies = {
  sources: value => fields(value, ['providers', 'websites', 'available']) && Array.isArray(value.providers)
    && value.providers.every(provider) && record(value.websites) && Object.values(value.websites).every(text)
    && typeof value.available === 'boolean',
  catalog: value => fields(value, ['items', 'more']) && Array.isArray(value.items)
    && value.items.every(item) && typeof value.more === 'boolean',
  details: value => fields(value, ['name', 'files']) && text(value.name) && Array.isArray(value.files) && value.files.every(file),
  description: value => fields(value, ['description', 'images']) && text(value.description)
    && Array.isArray(value.images) && value.images.every(image),
  'save-credential': value => value === true,
  'clear-credential': value => value === false,
}

// 回执错误不包含收到的正文，尤其不能在凭据操作失败时回显请求。
export function remoteReply(kind, value) {
  if (!replies[kind](value)) throw new Error('远程 Mod 回执格式无效。')
  return value
}
